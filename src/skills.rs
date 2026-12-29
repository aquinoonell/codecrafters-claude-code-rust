use std::fs;
use std::path::PathBuf;

pub struct Skill {
    pub name: String,
    pub description: String,
    pub fork: bool,
    body: String,
    dir: PathBuf,
}

impl Skill {
    /// The skill body with placeholders filled in, ready to send to the model.
    pub fn render(&self, arguments: &str) -> String {
        let body = substitute(&self.body, arguments);
        // Only skills that bundle other files need to know where they live.
        let bundled = fs::read_dir(&self.dir).is_ok_and(|entries| entries.count() > 1);
        if !bundled {
            return body;
        }
        format!(
            "Skill: {} (located at {})\nPaths in the instructions below are relative to that folder.\n\n{body}",
            self.name,
            self.dir.display()
        )
    }
}

pub fn discover() -> Vec<Skill> {
    let Ok(entries) = fs::read_dir(".claude/skills") else {
        return Vec::new();
    };
    let mut skills: Vec<Skill> = entries
        .flatten()
        .filter_map(|entry| {
            let dir = entry.path();
            let text = fs::read_to_string(dir.join("SKILL.md")).ok()?;
            let (frontmatter, body) = split_frontmatter(&text);
            Some(Skill {
                name: entry.file_name().to_string_lossy().into_owned(),
                description: field(&frontmatter, "description").unwrap_or_default(),
                fork: field(&frontmatter, "context").as_deref() == Some("fork"),
                body,
                dir,
            })
        })
        .collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

pub fn catalog(skills: &[Skill]) -> Option<String> {
    if skills.is_empty() {
        return None;
    }
    let list: Vec<String> = skills
        .iter()
        .map(|s| format!("- {}: {}", s.name, s.description))
        .collect();
    Some(format!(
        "You have access to the following skills:\n\n{}\n\nIf a skill matches the user's request, call the Skill tool with its name\nand follow the instructions it returns.",
        list.join("\n")
    ))
}

/// Splits "/a /b some text" into the skills [a, b] and the arguments "some text".
pub fn parse_invocation<'a>(prompt: &str, skills: &'a [Skill]) -> (Vec<&'a Skill>, String) {
    let mut found: Vec<&Skill> = Vec::new();
    let mut rest = prompt.trim();
    while let Some(after_slash) = rest.strip_prefix('/') {
        let end = after_slash
            .find(char::is_whitespace)
            .unwrap_or(after_slash.len());
        let Some(skill) = skills.iter().find(|s| s.name == after_slash[..end]) else {
            break;
        };
        // A forked skill always runs alone.
        if skill.fork && !found.is_empty() {
            break;
        }
        found.push(skill);
        rest = after_slash[end..].trim_start();
        if skill.fork {
            break;
        }
    }
    (found, rest.to_string())
}

/// Replaces $ARGUMENTS, $ARGUMENTS[n] and $n in one pass, so that
/// placeholders typed by the user are not expanded a second time.
fn substitute(body: &str, arguments: &str) -> String {
    let words: Vec<&str> = arguments.split_whitespace().collect();
    let word = |digits: &str| {
        let index = digits.parse::<usize>().ok();
        index.and_then(|i| words.get(i)).copied().unwrap_or("")
    };
    let digits_len = |s: &str| s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();

    let mut out = String::new();
    let mut rest = body;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];

        if let Some(after) = rest.strip_prefix("ARGUMENTS") {
            if let Some(inner) = after.strip_prefix('[') {
                let n = digits_len(inner);
                if n > 0 && inner[n..].starts_with(']') {
                    out.push_str(word(&inner[..n]));
                    rest = &inner[n + 1..];
                    continue;
                }
            }
            out.push_str(arguments);
            rest = after;
            continue;
        }

        let n = digits_len(rest);
        if n > 0 {
            out.push_str(word(&rest[..n]));
            rest = &rest[n..];
        } else {
            out.push('$');
        }
    }
    out.push_str(rest);
    out
}

fn split_frontmatter(text: &str) -> (Vec<String>, String) {
    let lines: Vec<&str> = text.lines().collect();
    if lines.first().map(|l| l.trim()) == Some("---")
        && let Some(end) = lines.iter().skip(1).position(|l| l.trim() == "---")
    {
        let frontmatter = lines[1..=end].iter().map(|l| l.to_string()).collect();
        let body = lines[end + 2..].join("\n").trim().to_string();
        return (frontmatter, body);
    }
    (Vec::new(), text.trim().to_string())
}

/// A small YAML reader: top-level "key: value", quoted values and indented continuations.
fn field(frontmatter: &[String], key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    let start = frontmatter.iter().position(|l| l.starts_with(&prefix))?;
    let first = frontmatter[start][prefix.len()..].trim();
    let mut parts = Vec::new();
    if !matches!(first, "" | "|" | ">" | "|-" | ">-") {
        parts.push(first);
    }
    parts.extend(
        frontmatter[start + 1..]
            .iter()
            .take_while(|l| l.starts_with(' ') || l.starts_with('\t'))
            .map(|l| l.trim()),
    );
    let value = parts.join(" ");
    let unquoted = ['"', '\'']
        .iter()
        .find_map(|&q| value.strip_prefix(q)?.strip_suffix(q));
    Some(unquoted.unwrap_or(&value).to_string())
}
