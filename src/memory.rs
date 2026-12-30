//! Persistent user memories carried over from code-cli, kept lean: JSON files,
//! substring search, no embedding/index dependency. Project memory lives in
//! `<workdir>/.freeloop/memory.json`; global memory in `~/.config/freeloop/memory.json`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const MAX_ENTRIES: usize = 128;
const MAX_CONTENT_CHARS: usize = 2_048;
const MAX_FILE_BYTES: u64 = 64 * 1024;
const MAX_CONTEXT_ENTRIES: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub created_unix_ms: u64,
}

#[derive(Debug)]
pub struct MemoryStore {
    path: PathBuf,
    entries: Vec<MemoryEntry>,
}

impl MemoryStore {
    pub fn load(path: PathBuf) -> Result<Self> {
        let entries = if path.exists() {
            let text = crate::tools::read_to_string_capped(&path, MAX_FILE_BYTES)
                .with_context(|| format!("read {}", path.display()))?;
            serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?
        } else {
            Vec::new()
        };
        Ok(Self { path, entries })
    }

    pub fn project(workdir: &Path) -> Result<Self> {
        Self::load(workdir.join(".freeloop/memory.json"))
    }

    pub fn global(home: &Path) -> Result<Self> {
        Self::load(home.join(".config/freeloop/memory.json"))
    }

    pub fn entries(&self) -> &[MemoryEntry] {
        &self.entries
    }

    pub fn add(&mut self, content: &str, tags: Vec<String>) -> Result<String> {
        let content = content.trim();
        if content.is_empty() {
            bail!("memory content must not be empty");
        }
        if content.chars().count() > MAX_CONTENT_CHARS {
            bail!("memory is too long (max {MAX_CONTENT_CHARS} chars)");
        }
        if self.entries.len() >= MAX_ENTRIES {
            bail!("memory store is full (max {MAX_ENTRIES} entries)");
        }
        let id = next_id();
        self.entries.push(MemoryEntry {
            id: id.clone(),
            content: content.to_string(),
            tags,
            created_unix_ms: unix_ms(),
        });
        self.save()?;
        Ok(id)
    }

    pub fn delete(&mut self, id_or_prefix: &str) -> Result<bool> {
        let before = self.entries.len();
        self.entries
            .retain(|e| e.id != id_or_prefix && !e.id.starts_with(id_or_prefix));
        let removed = self.entries.len() != before;
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    pub fn search(&self, query: &str) -> Vec<&MemoryEntry> {
        let q = query.to_lowercase();
        self.entries
            .iter()
            .filter(|e| {
                e.content.to_lowercase().contains(&q)
                    || e.tags.iter().any(|t| t.to_lowercase().contains(&q))
            })
            .collect()
    }

    fn save(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        let tmp = self.path.with_extension("json.tmp");
        let body = serde_json::to_string_pretty(&self.entries)?;
        std::fs::write(&tmp, body).with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("replace {}", self.path.display()))?;
        Ok(())
    }
}

static ID_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn next_id() -> String {
    format!(
        "mem-{:x}-{:x}",
        unix_ms(),
        ID_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

pub fn project_context(workdir: &Path) -> Option<String> {
    context_from(MemoryStore::project(workdir).ok()?, ".freeloop/memory.json")
}

pub fn global_context(home: &Path) -> Option<String> {
    context_from(
        MemoryStore::global(home).ok()?,
        "~/.config/freeloop/memory.json",
    )
}

fn context_from(store: MemoryStore, label: &str) -> Option<String> {
    if store.entries().is_empty() {
        return None;
    }
    let mut body = String::new();
    for entry in store.entries().iter().take(MAX_CONTEXT_ENTRIES) {
        body.push_str("- ");
        body.push_str(entry.content.trim());
        body.push('\n');
    }
    if store.entries().len() > MAX_CONTEXT_ENTRIES {
        body.push_str("[memory truncated]\n");
    }
    Some(format!("--- {label} ---\n{}", body.trim_end()))
}

pub fn render_entries<'a>(
    label: &str,
    entries: impl IntoIterator<Item = &'a MemoryEntry>,
) -> String {
    let mut out = String::new();
    for e in entries {
        let tags = if e.tags.is_empty() {
            String::new()
        } else {
            format!(" #{}", e.tags.join(" #"))
        };
        let preview: String = e.content.chars().take(160).collect();
        let ellipsis = if e.content.chars().count() > 160 {
            "…"
        } else {
            ""
        };
        out.push_str(&format!(
            "  [{label}] {}: {preview}{ellipsis}{tags}\n",
            e.id
        ));
    }
    out
}

/// Shared `/memory` command implementation for the TUI and ACP built-ins.
/// Returns `(reply, mutated)`; callers rebuild the system prompt after mutations.
pub fn command(args: &str, workdir: &Path, home: &Path) -> Result<(String, bool)> {
    let (action, rest) = match args.split_once(char::is_whitespace) {
        Some((a, r)) => (a, r.trim()),
        None => (args, ""),
    };
    if action.is_empty() || action == "help" {
        return Ok((usage().to_string(), false));
    }
    let mut project = MemoryStore::project(workdir)?;
    let mut global = MemoryStore::global(home)?;
    match action {
        "add" => {
            let (global_scope, content) = match rest.strip_prefix("--global") {
                Some(tail) => (true, tail.trim()),
                None => (false, rest),
            };
            let store = if global_scope {
                &mut global
            } else {
                &mut project
            };
            let scope = if global_scope { "global" } else { "project" };
            let id = store.add(content, vec!["manual".into()])?;
            Ok((format!("memory added ({scope}): {id}"), true))
        }
        "list" => {
            let mut out = render_entries("project", project.entries());
            out.push_str(&render_entries("global", global.entries()));
            if out.is_empty() {
                out = "no memories — /memory add <text>".into();
            } else {
                out = format!("memories:\n{}", out.trim_end());
            }
            Ok((out, false))
        }
        "search" => {
            if rest.is_empty() {
                bail!("usage: /memory search <query>");
            }
            let mut out = render_entries("project", project.search(rest));
            out.push_str(&render_entries("global", global.search(rest)));
            if out.is_empty() {
                out = format!("no memories matching '{rest}'");
            } else {
                out = format!("memories matching '{rest}':\n{}", out.trim_end());
            }
            Ok((out, false))
        }
        "delete" => {
            let id = rest.split_whitespace().next().unwrap_or("");
            if id.is_empty() {
                bail!("usage: /memory delete <id-or-prefix>");
            }
            if project.delete(id)? {
                Ok((format!("memory deleted (project): {id}"), true))
            } else if global.delete(id)? {
                Ok((format!("memory deleted (global): {id}"), true))
            } else {
                Ok((format!("no memory matching {id}"), false))
            }
        }
        other => bail!("unknown memory command '{other}'\n{}", usage()),
    }
}

pub fn usage() -> &'static str {
    "memory commands:\n  /memory add <text> — remember in this project\n  /memory add --global <text> — remember across projects\n  /memory list — list project + global memories\n  /memory search <query> — substring search\n  /memory delete <id-or-prefix> — delete a memory"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("freeloop-memory-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn add_list_search_delete_round_trip() {
        let dir = tempdir("round");
        let path = dir.join("memory.json");
        let mut store = MemoryStore::load(path.clone()).unwrap();
        let id = store.add("prefer cargo test", vec!["rust".into()]).unwrap();
        assert!(store.search("cargo").len() == 1);
        assert!(store.search("rust").len() == 1);
        let loaded = MemoryStore::load(path).unwrap();
        assert_eq!(loaded.entries()[0].content, "prefer cargo test");
        let mut loaded = loaded;
        assert!(loaded.delete(&id[..12]).unwrap());
        assert!(loaded.entries().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_rejects_empty_oversized_and_full_store() {
        let dir = tempdir("limits");
        let mut store = MemoryStore::load(dir.join("memory.json")).unwrap();
        assert!(store.add("   ", vec![]).is_err());
        assert!(
            store
                .add(&"x".repeat(MAX_CONTENT_CHARS + 1), vec![])
                .is_err()
        );
        for i in 0..MAX_ENTRIES {
            store.add(&format!("entry {i}"), vec![]).unwrap();
        }
        assert!(store.add("one too many", vec![]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn context_is_compact_and_labeled() {
        let dir = tempdir("ctx");
        let mut store = MemoryStore::load(dir.join("memory.json")).unwrap();
        store.add("use rust edition 2024", vec![]).unwrap();
        let ctx = context_from(store, "test-memory").unwrap();
        assert!(ctx.contains("--- test-memory ---"));
        assert!(ctx.contains("- use rust edition 2024"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
