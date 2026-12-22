// SPDX-License-Identifier: Apache-2.0

//! Edits Codex's `config.toml` with `toml_edit` (user decision 2026-12-16,
//! ADR-0028): only the `[mcp_servers.a-vm]` table changes; comments,
//! order and formatting elsewhere stay.

use toml_edit::{Array, DocumentMut, Item, Table, value};

/// Codex's table of MCP servers.
const SERVERS: &str = "mcp_servers";

fn parse(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>()
        .map_err(|e| format!("not valid TOML ({})", e.message()))
}

fn servers(doc: &mut DocumentMut) -> Result<&mut Table, String> {
    if !doc.contains_key(SERVERS) {
        let mut t = Table::new();
        t.set_implicit(true);
        doc.insert(SERVERS, Item::Table(t));
    }
    doc[SERVERS].as_table_mut().ok_or_else(|| {
        format!("`{SERVERS}` is not a table A-VM can edit (write it as [{SERVERS}.<name>] tables)")
    })
}

/// `text` with the server table `name` set to `command`, `args` and
/// `tool_timeout_sec`.
pub fn set(
    text: &str,
    name: &str,
    command: &str,
    args: &[String],
    tool_timeout_sec: u64,
) -> Result<String, String> {
    let mut doc = parse(text)?;
    let table = servers(&mut doc)?;
    let mut entry = Table::new();
    entry.insert("command", value(command));
    entry.insert("args", value(args.iter().collect::<Array>()));
    entry.insert("tool_timeout_sec", value(tool_timeout_sec as i64));
    match table.get_mut(name) {
        Some(Item::Table(old)) => {
            // Keep its place and the comments before it.
            let decor = old.decor().clone();
            let position = old.position();
            *old = entry;
            *old.decor_mut() = decor;
            if let Some(p) = position {
                old.set_position(Some(p));
            }
        }
        Some(_) => return Err(format!("`{SERVERS}.{name}` is not a table A-VM can edit")),
        None => {
            table.insert(name, Item::Table(entry));
        }
    }
    Ok(doc.to_string())
}

/// `text` without the server table `name`; `None` if it is not there.
pub fn remove(text: &str, name: &str) -> Result<Option<String>, String> {
    let mut doc = parse(text)?;
    let Some(table) = doc.get_mut(SERVERS).and_then(Item::as_table_mut) else {
        return Ok(None);
    };
    if table.remove(name).is_none() {
        return Ok(None);
    }
    if table.is_empty() && table.is_implicit() {
        doc.remove(SERVERS);
    }
    Ok(Some(doc.to_string()))
}

/// Whether the server table `name` exists.
pub fn has(text: &str, name: &str) -> Result<bool, String> {
    let doc = parse(text)?;
    Ok(doc
        .get(SERVERS)
        .and_then(Item::as_table)
        .is_some_and(|t| t.contains_key(name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "# my Codex settings\nmodel = \"gpt-5\"  # the model\n\n[mcp_servers.docs]\ncommand = \"npx\"\nargs = [\"-y\", \"docs-mcp\"]\n\n[profiles.fast]\nmodel = \"small\"\n";

    #[test]
    fn adds_replaces_and_removes_its_table_only() {
        let out = set(CONFIG, "a-vm", "/opt/a-vm/avm-mcp", &[], 660).unwrap();
        // Next to the other servers; the rest is kept.
        assert_eq!(
            out,
            CONFIG.replace(
                "\n[profiles.fast]",
                "\n[mcp_servers.a-vm]\ncommand = \"/opt/a-vm/avm-mcp\"\nargs = []\ntool_timeout_sec = 660\n\n[profiles.fast]"
            )
        );
        assert!(has(&out, "a-vm").unwrap());
        let again = set(
            &out,
            "a-vm",
            "/new/avm-mcp",
            &["--project".into(), "/p".into()],
            660,
        )
        .unwrap();
        assert!(
            again.contains("command = \"/new/avm-mcp\"\nargs = [\"--project\", \"/p\"]"),
            "{again}"
        );
        assert_eq!(again.matches("[mcp_servers.a-vm]").count(), 1);
        assert_eq!(remove(&again, "a-vm").unwrap().unwrap(), CONFIG);
        assert_eq!(remove(CONFIG, "a-vm").unwrap(), None);
    }

    #[test]
    fn an_empty_file_gets_just_the_table() {
        let out = set("", "a-vm", "C:\\A-VM\\avm-mcp.exe", &[], 660).unwrap();
        assert_eq!(
            out,
            "[mcp_servers.a-vm]\ncommand = 'C:\\A-VM\\avm-mcp.exe'\nargs = []\ntool_timeout_sec = 660\n"
        );
        assert_eq!(remove(&out, "a-vm").unwrap().unwrap(), "");
    }

    #[test]
    fn refuses_what_it_cannot_edit_safely() {
        assert!(
            set("model = ", "a-vm", "x", &[], 1)
                .unwrap_err()
                .contains("not valid TOML")
        );
        let inline = "mcp_servers = { docs = { command = \"x\" } }\n";
        assert!(
            set(inline, "a-vm", "x", &[], 1)
                .unwrap_err()
                .contains("not a table")
        );
        let odd = "[mcp_servers]\na-vm = 1\n";
        assert!(
            set(odd, "a-vm", "x", &[], 1)
                .unwrap_err()
                .contains("not a table")
        );
    }
}
