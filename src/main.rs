mod agent;
mod lsp;
mod lsp_client;
mod skills;
mod tools;

use async_openai::{Client, config::OpenAIConfig};
use clap::Parser;
use serde_json::{Value, json};
use std::{env, process};

#[derive(Parser)]
#[command(author, version, about)]
struct Args {
    #[arg(short = 'p', long)]
    prompt: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();

    let base_url = env::var("OPENROUTER_BASE_URL")
        .unwrap_or_else(|_| "https://openrouter.ai/api/v1".to_string());

    // CodeCrafters sets this to Claude Haiku in tests. Locally, set it to a free model.
    let model =
        env::var("OPENROUTER_MODEL").unwrap_or_else(|_| "anthropic/claude-haiku-4.5".to_string());

    let api_key = env::var("OPENROUTER_API_KEY").unwrap_or_else(|_| {
        eprintln!("OPENROUTER_API_KEY is not set.");
        process::exit(1);
    });

    let config = OpenAIConfig::new()
        .with_api_base(base_url)
        .with_api_key(api_key);

    // The LSP client must be connected before the first model request.
    let lsp = lsp::Lsp::from_environment()?;
    if lsp.is_some() {
        eprintln!("LSP client connected");
    }

    let mut agent = agent::Agent {
        client: Client::with_config(config),
        model,
        skills: skills::discover(),
        lsp,
    };

    let mut system = Vec::new();
    if let Some(catalog) = skills::catalog(&agent.skills) {
        system.push(catalog);
    }
    if agent.lsp.is_some() {
        system.push(lsp::SYSTEM_PROMPT.to_string());
    }

    let mut messages: Vec<Value> = Vec::new();
    if !system.is_empty() {
        messages.push(json!({"role": "system", "content": system.join("\n\n")}));
    }

    let (invoked, arguments) = skills::parse_invocation(&args.prompt, &agent.skills);
    if invoked.is_empty() {
        messages.push(json!({"role": "user", "content": args.prompt}));
    } else if invoked.len() == 1 && invoked[0].fork {
        // A forked skill typed by the user runs in its own conversation.
        let body = invoked[0].render(&arguments);
        let answer = agent.run(vec![json!({"role": "user", "content": body})], false).await?;
        println!("{answer}");
        return Ok(());
    } else {
        for skill in &invoked {
            messages.push(json!({"role": "user", "content": skill.render(&arguments)}));
        }
    }

    let answer = agent.run(messages, true).await?;
    println!("{answer}");
    Ok(())
}
