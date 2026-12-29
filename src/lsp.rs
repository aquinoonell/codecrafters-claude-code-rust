use crate::{lsp_client::LspClient, tools::string};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::error::Error;
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const SYSTEM_PROMPT: &str = "You have an LSP tool to find definitions and references (1-based positions). Edit files with Write, not shell commands, so the language server stays current. When a tool result contains <new-diagnostics>, use it to repair your edits.";

type Res<T> = Result<T, Box<dyn Error>>;

pub struct Lsp {
    client: LspClient,
    cwd: PathBuf,
    /// Open documents: URI -> last version sent.
    versions: HashMap<String, i64>,
    /// Diagnostics last seen for each URI.
    shown: HashMap<String, Vec<String>>,
    cursor: u64,
}

impl Lsp {
    pub fn from_environment() -> Res<Option<Self>> {
        let Some(client) = LspClient::from_environment()? else {
            return Ok(None);
        };
        Ok(Some(Self {
            client,
            cwd: std::env::current_dir()?,
            versions: HashMap::new(),
            shown: HashMap::new(),
            cursor: 0,
        }))
    }

    pub fn execute(&mut self, args: &Value) -> Res<String> {
        let operation = string(args, "operation")?;
        let method = match operation {
            "goToDefinition" => "textDocument/definition",
            "findReferences" => "textDocument/references",
            other => return Err(format!("Unsupported operation: {other}").into()),
        };
        let position = |key: &str| -> Res<u64> {
            args[key]
                .as_u64()
                .filter(|&n| n >= 1)
                .map(|n| n - 1)
                .ok_or_else(|| format!("{key} must be a positive integer").into())
        };
        let (line, character) = (position("line")?, position("character")?);

        let path = self.absolute(string(args, "filePath")?);
        let uri = to_uri(&path);
        if !self.versions.contains_key(&uri) {
            self.send_document(&path, &uri)?;
        }

        let mut params = json!({
            "textDocument": {"uri": uri},
            "position": {"line": line, "character": character},
        });
        if operation == "findReferences" {
            params["context"] = json!({"includeDeclaration": true});
        }
        let result = self
            .client
            .call("request", &json!({"method": method, "params": params}))?;

        // The server may return one location, a list, or null.
        let locations = match result {
            Value::Array(list) => list,
            Value::Null => Vec::new(),
            single => vec![single],
        };
        let found: Vec<(String, u64, u64)> = locations
            .iter()
            .filter_map(|location| {
                let uri = location["uri"].as_str().or(location["targetUri"].as_str())?;
                let range = if location["range"].is_null() {
                    &location["targetSelectionRange"]
                } else {
                    &location["range"]
                };
                let (line, column) = one_based(range)?;
                Some((self.relative(uri), line, column))
            })
            .collect();

        if operation == "goToDefinition" {
            if found.is_empty() {
                return Ok("No definition found.".to_string());
            }
            let lines: Vec<String> = found
                .iter()
                .map(|(file, line, column)| format!("Defined in {file}:{line}:{column}"))
                .collect();
            return Ok(lines.join("\n"));
        }

        if found.is_empty() {
            return Ok("No references found.".to_string());
        }
        let mut files: Vec<(&str, Vec<String>)> = Vec::new();
        for (file, line, column) in &found {
            let entry = format!("  Line {line}:{column}");
            match files.iter_mut().find(|(name, _)| name == file) {
                Some((_, entries)) => entries.push(entry),
                None => files.push((file.as_str(), vec![entry])),
            }
        }
        let mut out = format!("Found {} references across {} files:\n", found.len(), files.len());
        for (file, entries) in files {
            out.push_str(&format!("\n{file}:\n{}\n", entries.join("\n")));
        }
        Ok(out)
    }

    pub fn sync_after_write(&mut self, path: &str) -> Res<()> {
        let path = self.absolute(path);
        if self.language(&path).is_none() {
            return Ok(());
        }
        let uri = to_uri(&path);
        self.send_document(&path, &uri)
    }

    /// Sends didOpen for a new document and didChange for an open one.
    fn send_document(&mut self, path: &Path, uri: &str) -> Res<()> {
        let text = fs::read_to_string(path)?;
        let (version, method, params) = match self.versions.get(uri) {
            Some(previous) => (
                previous + 1,
                "textDocument/didChange",
                json!({
                    "textDocument": {"uri": uri, "version": previous + 1},
                    "contentChanges": [{"text": text}],
                }),
            ),
            None => {
                let language = self
                    .language(path)
                    .ok_or_else(|| format!("No language server for {}", path.display()))?;
                (
                    1,
                    "textDocument/didOpen",
                    json!({"textDocument": {"uri": uri, "languageId": language, "version": 1, "text": text}}),
                )
            }
        };
        self.client
            .call("notify", &json!({"method": method, "params": params}))?;
        // Recorded only once the notification has succeeded.
        self.versions.insert(uri.to_string(), version);
        Ok(())
    }

    /// Reads queued notifications and reports diagnostics not shown before.
    pub fn new_diagnostics(&mut self) -> Res<Option<String>> {
        let response = self
            .client
            .call("notifications", &json!({"after": self.cursor, "timeoutMs": 0}))?;
        self.cursor = response["cursor"].as_u64().unwrap_or(self.cursor);

        // Within one batch, the latest current report for a file wins.
        let mut latest: Vec<(&str, &Vec<Value>)> = Vec::new();
        for notification in response["notifications"].as_array().into_iter().flatten() {
            if notification["method"] != "textDocument/publishDiagnostics" {
                continue;
            }
            let params = &notification["params"];
            let (Some(uri), Some(list)) = (params["uri"].as_str(), params["diagnostics"].as_array())
            else {
                continue;
            };
            let stale = !params["version"].is_null()
                && params["version"].as_i64() != self.versions.get(uri).copied();
            if stale {
                continue;
            }
            latest.retain(|(other, _)| *other != uri);
            latest.push((uri, list));
        }

        let mut report = String::new();
        for (uri, list) in latest {
            let current: Vec<String> = list
                .iter()
                .filter_map(|d| {
                    let (line, column) = one_based(&d["range"])?;
                    let message = d["message"].as_str()?;
                    Some(format!("  [Line {line}:{column}] {message}"))
                })
                .collect();
            let before = self.shown.get(uri).cloned().unwrap_or_default();
            let new: Vec<&str> = current
                .iter()
                .filter(|d| !before.contains(d))
                .map(String::as_str)
                .collect();
            if !new.is_empty() {
                report.push_str(&format!("\n\n{}:\n{}", self.relative(uri), new.join("\n")));
            }
            self.shown.insert(uri.to_string(), current);
        }
        Ok((!report.is_empty()).then(|| {
            format!("<new-diagnostics>The following new diagnostic issues were detected:{report}</new-diagnostics>")
        }))
    }

    fn language(&self, path: &Path) -> Option<String> {
        let extension = format!(".{}", path.extension()?.to_str()?);
        self.client.extension_to_language.get(&extension).cloned()
    }

    /// Absolute path with "." and ".." removed, so each file has exactly one URI.
    fn absolute(&self, path: &str) -> PathBuf {
        let mut out = PathBuf::new();
        for part in self.cwd.join(path).components() {
            match part {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other),
            }
        }
        out
    }

    fn relative(&self, uri: &str) -> String {
        let path = from_uri(uri);
        path.strip_prefix(&self.cwd)
            .unwrap_or(&path)
            .display()
            .to_string()
    }
}

fn one_based(range: &Value) -> Option<(u64, u64)> {
    let start = &range["start"];
    Some((start["line"].as_u64()? + 1, start["character"].as_u64()? + 1))
}

fn to_uri(path: &Path) -> String {
    let mut uri = "file://".to_string();
    for byte in path.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

fn from_uri(uri: &str) -> PathBuf {
    let raw = uri.strip_prefix("file://").unwrap_or(uri).as_bytes();
    let mut bytes = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let escaped = (raw[i] == b'%')
            .then(|| raw.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                bytes.push(byte);
                i += 3;
            }
            None => {
                bytes.push(raw[i]);
                i += 1;
            }
        }
    }
    PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
}
