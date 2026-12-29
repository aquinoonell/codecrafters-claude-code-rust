use crate::{lsp::Lsp, skills::Skill, tools};
use async_openai::{Client, config::OpenAIConfig};
use serde_json::{Value, json};
use std::error::Error;
use std::future::Future;
use std::pin::Pin;

/// Stops a confused model from looping forever (and eating your free quota).
const MAX_TURNS: usize = 40;

pub struct Agent {
    pub client: Client<OpenAIConfig>,
    pub model: String,
    pub skills: Vec<Skill>,
    pub lsp: Option<Lsp>,
}

type AgentFuture<'a> = Pin<Box<dyn Future<Output = Result<String, Box<dyn Error>>> + 'a>>;

impl Agent {
    /// Runs one conversation until the model stops asking for tools.
    /// Boxed because a subagent calls this recursively.
    pub fn run<'a>(&'a mut self, mut messages: Vec<Value>, allow_skills: bool) -> AgentFuture<'a> {
        Box::pin(async move {
            let specs = tools::specs(allow_skills && !self.skills.is_empty(), self.lsp.is_some());

            for _ in 0..MAX_TURNS {
                self.add_diagnostics(&mut messages);

                let response: Value = self
                    .client
                    .chat()
                    .create_byot(json!({
                        "model": self.model,
                        "messages": messages,
                        "tools": specs,
                    }))
                    .await?;

                let message = response["choices"][0]["message"].clone();
                if message.is_null() {
                    return Err(format!("Unexpected API response: {response}").into());
                }
                messages.push(message.clone());

                let calls = message["tool_calls"].as_array().cloned().unwrap_or_default();
                if calls.is_empty() {
                    return Ok(message["content"].as_str().unwrap_or_default().to_string());
                }

                for call in calls {
                    let name = call["function"]["name"].as_str().unwrap_or_default();
                    let raw = call["function"]["arguments"].as_str().unwrap_or("{}");
                    eprintln!("Tool call: {name} {raw}");

                    // Errors go back to the model so that it can correct itself.
                    let result = match serde_json::from_str::<Value>(raw) {
                        Ok(args) => self.execute(name, &args).await,
                        Err(e) => Err(format!("Invalid JSON arguments: {e}").into()),
                    }
                    .unwrap_or_else(|e| format!("Error: {e}"));

                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call["id"],
                        "content": result,
                    }));
                }
            }
            Err(format!("Stopped after {MAX_TURNS} turns without a final answer").into())
        })
    }

    async fn execute(&mut self, name: &str, args: &Value) -> Result<String, Box<dyn Error>> {
        match name {
            "Read" => tools::read(args),
            "Write" => {
                let path = tools::write(args)?;
                if let Some(lsp) = self.lsp.as_mut()
                    && let Err(e) = lsp.sync_after_write(&path)
                {
                    eprintln!("LSP sync failed: {e}");
                }
                Ok(format!("Wrote {path}"))
            }
            "Bash" => tools::bash(args),
            "Skill" => self.run_skill(args).await,
            "LSP" => match self.lsp.as_mut() {
                Some(lsp) => lsp.execute(args),
                None => Err("LSP is not configured".into()),
            },
            other => Err(format!("Unknown tool: {other}").into()),
        }
    }

    async fn run_skill(&mut self, args: &Value) -> Result<String, Box<dyn Error>> {
        let name = tools::string(args, "name")?.trim_start_matches('/');
        let skill = self
            .skills
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| format!("No skill named {name}"))?;
        let body = skill.render(args["args"].as_str().unwrap_or_default());
        if !skill.fork {
            return Ok(body);
        }
        // Subagent: a fresh conversation holding only the skill's body.
        let answer = self.run(vec![json!({"role": "user", "content": body})], false).await?;
        Ok(format!("Skill {name} ran in a separate context and returned: {answer}"))
    }

    /// Appends new language-server diagnostics to the latest tool result.
    fn add_diagnostics(&mut self, messages: &mut [Value]) {
        let Some(lsp) = self.lsp.as_mut() else { return };
        let Some(last) = messages.last_mut() else { return };
        if last["role"] != "tool" {
            return;
        }
        match lsp.new_diagnostics() {
            Ok(Some(report)) => {
                let content = last["content"].as_str().unwrap_or_default();
                last["content"] = json!(format!("{content}\n\n{report}"));
            }
            Ok(None) => {}
            Err(e) => eprintln!("Could not read diagnostics: {e}"),
        }
    }
}
