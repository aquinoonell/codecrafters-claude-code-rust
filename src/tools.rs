use serde_json::{Value, json};
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

const MAX_BASH_OUTPUT: usize = 30_000;

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": {"type": "object", "properties": properties, "required": required},
        }
    })
}

pub fn specs(skills: bool, lsp: bool) -> Vec<Value> {
    let text = |description: &str| json!({"type": "string", "description": description});
    let mut specs = vec![
        spec(
            "Read",
            "Read and return the contents of a file",
            json!({"file_path": text("The path to the file to read")}),
            &["file_path"],
        ),
        spec(
            "Write",
            "Write content to a file, replacing anything already there",
            json!({
                "file_path": text("The path of the file to write to"),
                "content": text("The complete content of the file"),
            }),
            &["file_path", "content"],
        ),
        spec(
            "Bash",
            "Execute a shell command",
            json!({"command": text("The command to execute")}),
            &["command"],
        ),
    ];
    if skills {
        specs.push(spec(
            "Skill",
            "Load a skill's instructions into the conversation",
            json!({
                "name": text("The name of the skill to use"),
                "args": text("Optional arguments for the skill"),
            }),
            &["name"],
        ));
    }
    if lsp {
        specs.push(spec(
            "LSP",
            "Code navigation. goToDefinition returns where a symbol is defined; findReferences returns every place it is used. Positions are 1-based.",
            json!({
                "operation": {"type": "string", "enum": ["goToDefinition", "findReferences"]},
                "filePath": text("Absolute path, or a path relative to the current working directory"),
                "line": {"type": "integer", "minimum": 1, "description": "1-based line number of the symbol"},
                "character": {"type": "integer", "minimum": 1, "description": "1-based column in UTF-16 code units"},
            }),
            &["operation", "filePath", "line", "character"],
        ));
    }
    specs
}

pub fn string<'a>(args: &'a Value, key: &str) -> Result<&'a str, Box<dyn Error>> {
    args[key]
        .as_str()
        .ok_or_else(|| format!("Missing string argument: {key}").into())
}

pub fn read(args: &Value) -> Result<String, Box<dyn Error>> {
    Ok(fs::read_to_string(string(args, "file_path")?)?)
}

/// Writes the file and returns its path.
pub fn write(args: &Value) -> Result<String, Box<dyn Error>> {
    let path = string(args, "file_path")?;
    let content = string(args, "content")?;
    if let Some(parent) = Path::new(path).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    Ok(path.to_string())
}

pub fn bash(args: &Value) -> Result<String, Box<dyn Error>> {
    let output = Command::new("bash")
        .arg("-c")
        .arg(string(args, "command")?)
        .stdin(Stdio::null())
        .output()?;
    let mut result = String::from_utf8_lossy(&output.stdout).into_owned();
    result.push_str(&String::from_utf8_lossy(&output.stderr));
    if result.len() > MAX_BASH_OUTPUT {
        // Keep the end, where errors and test summaries usually are.
        let mut start = result.len() - MAX_BASH_OUTPUT;
        while !result.is_char_boundary(start) {
            start += 1;
        }
        result = format!("(earlier output cut)\n{}", &result[start..]);
    }
    if !output.status.success() {
        result.push_str(&format!("\nCommand failed: {}", output.status));
    }
    Ok(result)
}
