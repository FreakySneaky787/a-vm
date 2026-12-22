// SPDX-License-Identifier: Apache-2.0

//! Edits one member of a JSON document in place (ADR-0028): the text
//! outside that member stays byte for byte, so the user's formatting, key
//! order and line endings survive. The document is checked with
//! `serde_json` before and after; a file it cannot parse (for example one
//! with comments) is refused.

use std::ops::Range;

use serde_json::Value;

/// One member of an object: its key and where its key and value are.
#[derive(Debug)]
struct Member {
    key: String,
    /// From the key's opening quote.
    start: usize,
    value: Range<usize>,
}

fn skip_ws(text: &[u8], mut i: usize) -> usize {
    while i < text.len() && matches!(text[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

/// The end of the string whose opening quote is at `i`.
fn string_end(text: &[u8], mut i: usize) -> usize {
    i += 1;
    while i < text.len() {
        match text[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    i
}

/// The end of the value that starts at `i` (the document is valid JSON).
fn value_end(text: &[u8], i: usize) -> usize {
    match text[i] {
        b'"' => string_end(text, i),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut j = i;
            while j < text.len() {
                match text[j] {
                    b'"' => {
                        j = string_end(text, j);
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return j + 1;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            j
        }
        _ => {
            let mut j = i;
            while j < text.len()
                && !matches!(text[j], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
            {
                j += 1;
            }
            j
        }
    }
}

/// The members of the object whose `{` is at `open`, and its `}`.
fn members(text: &str, open: usize) -> Result<(Vec<Member>, usize), String> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = skip_ws(b, open + 1);
    if b.get(i) == Some(&b'}') {
        return Ok((out, i));
    }
    loop {
        let start = i;
        let key_end = string_end(b, i);
        let key: String = serde_json::from_str(&text[start..key_end])
            .map_err(|e| format!("cannot read a key: {e}"))?;
        i = skip_ws(b, key_end);
        i = skip_ws(b, i + 1); // the colon
        let end = value_end(b, i);
        out.push(Member {
            key,
            start,
            value: i..end,
        });
        i = skip_ws(b, end);
        match b.get(i) {
            Some(b',') => i = skip_ws(b, i + 1),
            Some(b'}') => return Ok((out, i)),
            _ => return Err("unexpected text in an object".into()),
        }
    }
}

/// The whitespace before `pos` on its line, if only whitespace is there.
fn indent_at(text: &str, pos: usize) -> Option<&str> {
    let line_start = text[..pos].rfind('\n').map_or(0, |n| n + 1);
    let before = &text[line_start..pos];
    before
        .chars()
        .all(|c| c == ' ' || c == '\t')
        .then_some(before)
}

/// The indentation of the line `pos` is on.
fn line_indent(text: &str, pos: usize) -> &str {
    let line_start = text[..pos].rfind('\n').map_or(0, |n| n + 1);
    let line = &text[line_start..];
    let n = line.len() - line.trim_start_matches([' ', '\t']).len();
    &line[..n]
}

/// `value` as JSON at `indent`, pretty unless `compact`.
fn render(value: &Value, indent: &str, newline: &str, compact: bool) -> String {
    if compact {
        return value.to_string();
    }
    let pretty = serde_json::to_string_pretty(value).expect("a Value always serializes");
    pretty.replace('\n', &format!("{newline}{indent}"))
}

/// `{ path[1..]: value }` nested, for a member that does not exist yet.
fn nest(path: &[&str], value: &Value) -> Value {
    path.iter()
        .rev()
        .fold(value.clone(), |v, key| serde_json::json!({ *key: v }))
}

fn find<'a>(members: &'a [Member], key: &str) -> Result<Option<(usize, &'a Member)>, String> {
    let mut found = members.iter().enumerate().filter(|(_, m)| m.key == key);
    let first = found.next();
    if found.next().is_some() {
        return Err(format!("the key {key:?} appears twice"));
    }
    Ok(first)
}

fn top_object(text: &str) -> Result<usize, String> {
    let i = skip_ws(text.as_bytes(), 0);
    (text.as_bytes().get(i) == Some(&b'{'))
        .then_some(i)
        .ok_or_else(|| "the file is not a JSON object".into())
}

fn parse(text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| format!("not valid JSON ({e})"))
}

/// `v` with `path` set to `value` (objects on the way created), or
/// removed when `value` is `None`.
fn edited(mut v: Value, path: &[&str], value: Option<&Value>) -> Value {
    let mut cur = &mut v;
    for key in &path[..path.len() - 1] {
        let Some(obj) = cur.as_object_mut() else {
            return v;
        };
        if value.is_none() && !obj.contains_key(*key) {
            return v;
        }
        cur = obj
            .entry(*key)
            .or_insert_with(|| Value::Object(Default::default()));
    }
    if let Some(obj) = cur.as_object_mut() {
        let last = path[path.len() - 1];
        match value {
            Some(value) => {
                obj.insert(last.to_owned(), value.clone());
            }
            None => {
                obj.remove(last);
            }
        }
    }
    v
}

/// Checks that `after` is `before` with exactly that one edit.
fn check(before: &Value, after: &str, path: &[&str], value: Option<&Value>) -> Result<(), String> {
    let after = parse(after).map_err(|e| format!("internal error: the edit is {e}"))?;
    if after != edited(before.clone(), path, value) {
        return Err("internal error: the edit changed more than A-VM's entry".into());
    }
    Ok(())
}

/// `text` with the member at `path` set to `value`: replaced where it
/// exists, else added as the last member of its object (objects on the way
/// are created).
pub fn set(text: &str, path: &[&str], value: &Value) -> Result<String, String> {
    let before = parse(text)?;
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut open = top_object(text)?;
    for (depth, key) in path.iter().enumerate() {
        let (ms, close) = members(text, open)?;
        let compact =
            !text[open..ms.first().map_or(close, |m| m.start)].contains('\n') && !ms.is_empty();
        match find(&ms, key)? {
            Some((_, m)) if depth + 1 < path.len() => {
                if text.as_bytes()[m.value.start] != b'{' {
                    return Err(format!("{key:?} is not an object"));
                }
                open = m.value.start;
            }
            Some((_, m)) => {
                let indent = line_indent(text, m.start);
                let out = format!(
                    "{}{}{}",
                    &text[..m.value.start],
                    render(value, indent, newline, compact),
                    &text[m.value.end..]
                );
                check(&before, &out, path, Some(value))?;
                return Ok(out);
            }
            None => {
                let new = nest(&path[depth + 1..], value);
                let key_text = Value::from(*key).to_string();
                let out = match ms.last() {
                    Some(last) => {
                        let indent = indent_at(text, ms[0].start).unwrap_or("");
                        let member =
                            format!("{key_text}: {}", render(&new, indent, newline, compact));
                        let sep = if compact {
                            ", ".to_owned()
                        } else {
                            format!(",{newline}{indent}")
                        };
                        format!(
                            "{}{sep}{member}{}",
                            &text[..last.value.end],
                            &text[last.value.end..]
                        )
                    }
                    None => {
                        let outer = line_indent(text, open);
                        let indent = format!("{outer}  ");
                        let member =
                            format!("{key_text}: {}", render(&new, &indent, newline, false));
                        format!(
                            "{}{newline}{indent}{member}{newline}{outer}{}",
                            &text[..open + 1],
                            &text[close..]
                        )
                    }
                };
                check(&before, &out, path, Some(value))?;
                return Ok(out);
            }
        }
    }
    unreachable!("the path is not empty")
}

/// `text` without the member at `path`; `None` if it is not there.
pub fn remove(text: &str, path: &[&str]) -> Result<Option<String>, String> {
    let before = parse(text)?;
    let mut open = top_object(text)?;
    for (depth, key) in path.iter().enumerate() {
        let (ms, close) = members(text, open)?;
        let Some((i, m)) = find(&ms, key)? else {
            return Ok(None);
        };
        if depth + 1 < path.len() {
            if text.as_bytes()[m.value.start] != b'{' {
                return Ok(None);
            }
            open = m.value.start;
            continue;
        }
        let range = if ms.len() == 1 {
            open + 1..close
        } else if i > 0 {
            ms[i - 1].value.end..m.value.end
        } else {
            m.start..ms[1].start
        };
        let out = format!("{}{}", &text[..range.start], &text[range.end..]);
        check(&before, &out, path, None)?;
        return Ok(Some(out));
    }
    unreachable!("the path is not empty")
}

/// The value at `path`, if the document has one.
pub fn get(text: &str, path: &[&str]) -> Result<Option<Value>, String> {
    let v = parse(text)?;
    Ok(path.iter().try_fold(&v, |v, k| v.get(*k)).cloned())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const PATH: &[&str] = &["mcpServers", "a-vm"];

    fn entry() -> Value {
        json!({"command": "/opt/a-vm/avm-mcp", "args": []})
    }

    #[test]
    fn adds_to_an_existing_list_and_keeps_everything_else() {
        let text = "{\n    \"theme\": \"dark\", \"zeta\": 1,\n    \"mcpServers\": {\n        \"other\": {\"command\": \"x\"}\n    }\n}\n";
        let out = set(text, PATH, &entry()).unwrap();
        assert_eq!(
            out,
            "{\n    \"theme\": \"dark\", \"zeta\": 1,\n    \"mcpServers\": {\n        \"other\": {\"command\": \"x\"},\n        \"a-vm\": {\n          \"args\": [],\n          \"command\": \"/opt/a-vm/avm-mcp\"\n        }\n    }\n}\n"
        );
        // Again: replaced in place, nothing else moves.
        let again = set(&out, PATH, &json!({"command": "/new", "args": ["-v"]})).unwrap();
        assert!(again.starts_with("{\n    \"theme\": \"dark\", \"zeta\": 1,"));
        assert_eq!(
            get(&again, PATH).unwrap(),
            Some(json!({"command": "/new", "args": ["-v"]}))
        );
        // Removed: the file is as it was.
        assert_eq!(remove(&out, PATH).unwrap().unwrap(), text);
    }

    #[test]
    fn creates_the_list_and_the_file_content() {
        let out = set("{}\n", PATH, &entry()).unwrap();
        assert_eq!(
            out,
            "{\n  \"mcpServers\": {\n    \"a-vm\": {\n      \"args\": [],\n      \"command\": \"/opt/a-vm/avm-mcp\"\n    }\n  }\n}\n"
        );
        let text = "{\r\n  \"a\": [1, {\"b\": \"}\\\"{\"}]\r\n}";
        let out = set(text, PATH, &entry()).unwrap();
        assert!(
            out.starts_with("{\r\n  \"a\": [1, {\"b\": \"}\\\"{\"}],\r\n  \"mcpServers\": {\r\n")
        );
        assert!(
            !out.replace("\r\n", "").contains('\n'),
            "CRLF kept: {out:?}"
        );
        assert_eq!(
            remove(&out, PATH).unwrap().unwrap(),
            "{\r\n  \"a\": [1, {\"b\": \"}\\\"{\"}],\r\n  \"mcpServers\": {}\r\n}"
        );
    }

    #[test]
    fn compact_files_stay_compact() {
        let out = set(r#"{"x":1,"mcpServers":{"o":{}}}"#, PATH, &entry()).unwrap();
        assert_eq!(
            out,
            r#"{"x":1,"mcpServers":{"o":{}, "a-vm": {"args":[],"command":"/opt/a-vm/avm-mcp"}}}"#
        );
    }

    #[test]
    fn removes_first_middle_and_last_members() {
        let text =
            "{\n  \"mcpServers\": {\n    \"a-vm\": {},\n    \"b\": {},\n    \"c\": {}\n  }\n}";
        assert_eq!(
            remove(text, PATH).unwrap().unwrap(),
            "{\n  \"mcpServers\": {\n    \"b\": {},\n    \"c\": {}\n  }\n}"
        );
        let text = "{\"mcpServers\": {\"b\": 1, \"a-vm\": 2, \"c\": 3}}";
        assert_eq!(
            remove(text, PATH).unwrap().unwrap(),
            "{\"mcpServers\": {\"b\": 1, \"c\": 3}}"
        );
        assert_eq!(remove("{\"mcpServers\": {}}", PATH).unwrap(), None);
        assert_eq!(remove("{}", PATH).unwrap(), None);
    }

    #[test]
    fn refuses_what_it_cannot_edit_safely() {
        for (text, why) in [
            ("{ // comment\n}", "not valid JSON"),
            ("[1]", "not a JSON object"),
            ("{\"mcpServers\": []}", "is not an object"),
            (
                "{\"mcpServers\": {\"a-vm\": 1, \"a-vm\": 2}}",
                "appears twice",
            ),
        ] {
            let e = set(text, PATH, &entry()).unwrap_err();
            assert!(e.contains(why), "{text}: {e}");
        }
    }

    #[test]
    fn escaped_keys_are_compared_decoded() {
        let text = "{\"mcp\\u0053ervers\": {\"a\\u002dvm\": 1}}";
        assert_eq!(get(text, PATH).unwrap(), Some(json!(1)));
        assert_eq!(
            remove(text, PATH).unwrap().unwrap(),
            "{\"mcp\\u0053ervers\": {}}"
        );
    }
}
