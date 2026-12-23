// SPDX-License-Identifier: Apache-2.0

//! The text of a problem report (ADR-0036): replacing names and secrets,
//! and cutting the text to a length an issue form accepts.
//!
//! Pure functions, used by `avmd` for the full report and by the clients
//! for the reduced one when `avmd` does not answer. Replacing too much is
//! better than too little: these functions run over log lines and error
//! messages, never over the facts A-VM writes into a report itself.

/// Most characters a report has. An issue on GitHub takes 65,536.
pub const MAX_REPORT_CHARS: usize = 60_000;
/// Longest line of a log section; longer ones are cut.
const MAX_LOG_LINE: usize = 500;
/// Runs of hexadecimal digits from this length on are keys, tokens or
/// digests. A-VM's own ids are shorter.
const MIN_HEX_KEY: usize = 40;
/// The same for runs of Base64 characters.
const MIN_BASE64_KEY: usize = 40;

/// Where A-VM's messages name things without quotation marks, or did in
/// older versions whose log lines and audit entries still exist. What
/// follows is a name or a list of them.
const UNQUOTED: [&str; 4] = [
    " refused the login for user ",
    "console session of VM ",
    " kept VM(s) ",
    " is used by the VM(s) ",
];

/// What a known word is, which decides where it may end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The name of a VM, a template and so on: `-`, `_` and a dot inside a
    /// word belong to the word, so `deb` is not found in `deb-2` and `test`
    /// not in `test.run`.
    Name,
    /// The account or the computer: found next to any of those, too.
    Person,
}

#[derive(Debug, Clone)]
struct Word {
    /// Normalized with [`norm`].
    text: Vec<char>,
    placeholder: String,
    kind: Kind,
}

/// Replaces what identifies the user, and secrets.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    /// The home directory's parts, lowercase, without separators.
    home: Option<Vec<Vec<char>>>,
    words: Vec<Word>,
    secrets: Vec<Vec<char>>,
}

/// Lowercase, and `_` as `-`: a guest's computer name is made from the
/// VM's name that way.
fn norm(c: char) -> char {
    match c {
        '_' => '-',
        c => c.to_lowercase().next().unwrap_or(c),
    }
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn is_sep(c: char) -> bool {
    c == '/' || c == '\\'
}

/// The length of the match of `pattern` at `at`, compared with `f`.
fn matches_at(text: &[char], at: usize, pattern: &[char], f: fn(char) -> char) -> bool {
    text.len() >= at + pattern.len() && pattern.iter().zip(&text[at..]).all(|(p, c)| *p == f(*c))
}

/// Skips one or more path separators; `None` if there is none.
fn skip_seps(text: &[char], at: usize) -> Option<usize> {
    let n = text[at..].iter().take_while(|c| is_sep(**c)).count();
    (n > 0).then_some(at + n)
}

/// Whether a word may begin at `at`.
fn starts_word(text: &[char], at: usize, kind: Kind) -> bool {
    let Some(before) = at.checked_sub(1).map(|i| text[i]) else {
        return true;
    };
    match kind {
        Kind::Person => !before.is_alphanumeric(),
        Kind::Name => {
            let inner_dot = before == '.' && at >= 2 && text[at - 2].is_alphanumeric();
            !(before.is_alphanumeric() || before == '-' || before == '_' || inner_dot)
        }
    }
}

/// Whether a word may end before `end`.
fn ends_word(text: &[char], end: usize, kind: Kind) -> bool {
    let Some(after) = text.get(end).copied() else {
        return true;
    };
    match kind {
        Kind::Person => !after.is_alphanumeric(),
        Kind::Name => {
            let inner_dot = after == '.' && text.get(end + 1).is_some_and(|c| c.is_alphanumeric());
            !(after.is_alphanumeric() || after == '-' || after == '_' || inner_dot)
        }
    }
}

impl Redactor {
    /// The user's home directory; shown as `~`.
    pub fn home(&mut self, path: &str) {
        let parts: Vec<Vec<char>> = path
            .split(is_sep)
            .filter(|p| !p.is_empty())
            .map(|p| p.chars().map(lower).collect())
            .collect();
        if !parts.is_empty() {
            self.home = Some(parts);
        }
    }

    /// The user's account name; shown as `<user>`. One that says nothing
    /// about a person stays: replacing `avm` would garble every command.
    pub fn user(&mut self, name: &str) {
        const NOBODY: [&str; 4] = ["avm", "avmd", "root", "user"];
        if !NOBODY.iter().any(|n| name.eq_ignore_ascii_case(n)) {
            self.word(name, "<user>", Kind::Person);
        }
    }

    /// The computer's name; shown as `<computer>`.
    pub fn computer(&mut self, name: &str) {
        self.word(name, "<computer>", Kind::Person);
    }

    /// A password or another secret A-VM knows; shown as `<secret>`.
    pub fn secret(&mut self, secret: &str) {
        if !secret.is_empty() {
            self.secrets.push(secret.chars().collect());
            self.secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        }
    }

    /// A name the user gave to something of `kind` (`vm`, `template`, …).
    /// Returns what stands for it, for example `vm-1`; the same name of the
    /// same kind always gets the same.
    pub fn name(&mut self, kind: &str, name: &str) -> String {
        let text: Vec<char> = name.trim().chars().map(norm).collect();
        let prefix = format!("{kind}-");
        let of_kind = |w: &&Word| {
            w.placeholder
                .strip_prefix(&prefix)
                .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
        };
        if let Some(w) = self.words.iter().filter(of_kind).find(|w| w.text == text) {
            return w.placeholder.clone();
        }
        let placeholder = format!("{prefix}{}", self.words.iter().filter(of_kind).count() + 1);
        self.word(name, &placeholder, Kind::Name);
        placeholder
    }

    fn word(&mut self, name: &str, placeholder: &str, kind: Kind) {
        let text: Vec<char> = name.trim().chars().map(norm).collect();
        if text.is_empty() {
            return;
        }
        self.words.push(Word {
            text,
            placeholder: placeholder.to_owned(),
            kind,
        });
        // The longest first, so that a name that begins like another one
        // is not cut in two. The sort keeps the order of equal lengths.
        self.words.sort_by_key(|w| std::cmp::Reverse(w.text.len()));
    }

    /// The end of the home directory's path at `at`, if it stands there.
    fn home_at(&self, text: &[char], at: usize) -> Option<usize> {
        let parts = self.home.as_ref()?;
        let mut end = at;
        // `/home/x` begins with a separator, `C:\Users\x` with its drive.
        if !parts[0].contains(&':') {
            end = skip_seps(text, end)?;
        }
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                end = skip_seps(text, end)?;
            }
            if !matches_at(text, end, part, lower) {
                return None;
            }
            end += part.len();
        }
        ends_word(text, end, Kind::Name).then_some(end)
    }

    /// For another account's directory (`…\Users\x`, `/home/x`, also the
    /// short form `MAXMUS~1`): where the account's name begins and ends.
    fn account_at(text: &[char], at: usize) -> Option<(usize, usize)> {
        let start = skip_seps(text, at)?;
        let start = ["users", "home"].iter().find_map(|dir| {
            let dir: Vec<char> = dir.chars().collect();
            matches_at(text, start, &dir, lower)
                .then(|| skip_seps(text, start + dir.len()))
                .flatten()
        })?;
        let len = text[start..]
            .iter()
            .take_while(|c| !is_sep(**c) && !c.is_whitespace() && !matches!(c, '"' | '\'' | '<'))
            .count();
        let name: String = text[start..start + len].iter().map(|c| lower(*c)).collect();
        (len > 0 && name != "public").then_some((start, start + len))
    }

    fn secret_at(&self, text: &[char], at: usize) -> Option<usize> {
        self.secrets
            .iter()
            .find(|s| {
                matches_at(text, at, s, |c| c)
                    // A very short one would be found inside many words.
                    && (s.len() >= 4
                        || (starts_word(text, at, Kind::Person)
                            && ends_word(text, at + s.len(), Kind::Person)))
            })
            .map(|s| at + s.len())
    }

    /// The end of a key, token or digest that begins at `at`.
    fn key_at(text: &[char], at: usize) -> Option<usize> {
        let base64 = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=');
        let before = at.checked_sub(1).map(|i| text[i]);
        if !before.is_some_and(|c| c.is_ascii_alphanumeric()) {
            let hex = text[at..]
                .iter()
                .take_while(|c| c.is_ascii_hexdigit())
                .count();
            if hex >= MIN_HEX_KEY {
                return Some(at + hex);
            }
        }
        if before.is_some_and(base64) {
            return None;
        }
        let run = &text[at..at + text[at..].iter().take_while(|c| base64(**c)).count()];
        let has = |f: fn(&char) -> bool| run.iter().any(f);
        (run.len() >= MIN_BASE64_KEY
            && has(char::is_ascii_uppercase)
            && has(char::is_ascii_lowercase)
            && has(char::is_ascii_digit))
        .then_some(at + run.len())
    }

    fn word_at(&self, text: &[char], at: usize) -> Option<(usize, &str)> {
        self.words.iter().find_map(|w| {
            let end = at + w.text.len();
            (matches_at(text, at, &w.text, norm)
                && starts_word(text, at, w.kind)
                && ends_word(text, end, w.kind))
            .then_some((end, w.placeholder.as_str()))
        })
    }

    /// `text` without the known names, the home directory and other
    /// accounts' directories, known secrets, and anything that looks like
    /// a key or a token.
    pub fn known(&self, text: &str) -> String {
        let text: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        while at < text.len() {
            if let Some(end) = self.secret_at(&text, at) {
                out.push_str("<secret>");
                at = end;
            } else if let Some(end) = self.home_at(&text, at) {
                out.push('~');
                at = end;
            } else if let Some((start, end)) = Self::account_at(&text, at) {
                out.extend(&text[at..start]);
                out.push_str("<user>");
                at = end;
            } else if let Some((end, placeholder)) = self.word_at(&text, at) {
                out.push_str(placeholder);
                at = end;
            } else if let Some(end) = Self::key_at(&text, at) {
                out.push_str("<key>");
                at = end;
            } else {
                out.push(text[at]);
                at += 1;
            }
        }
        out
    }

    /// Like [`known`](Self::known), and whatever else stands in double
    /// quotation marks becomes `<name>`: A-VM's messages quote names, and
    /// those of deleted or renamed things are not known any more. For
    /// A-VM's own log lines and errors.
    pub fn message(&self, text: &str) -> String {
        self.known(text)
            .split('\n')
            .map(|line| self.unquote(&command_names(&bare_names(line))))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn unquote(&self, line: &str) -> String {
        let mut out = String::with_capacity(line.len());
        let mut rest = line;
        while let Some(open) = rest.find('"') {
            out.push_str(&rest[..open]);
            let inside = &rest[open + 1..];
            // The closing mark; `\"` is one inside the name. Without one
            // the message was cut: the rest of the line is the name.
            let mut escaped = false;
            let close = inside.char_indices().find_map(|(i, c)| {
                let end = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                end.then_some(i)
            });
            let content = &inside[..close.unwrap_or(inside.len())];
            let known = self.words.iter().any(|w| w.placeholder == content);
            out.push('"');
            out.push_str(if known { content } else { "<name>" });
            match close {
                Some(close) => {
                    out.push('"');
                    rest = &inside[close + 1..];
                }
                None => return out,
            }
        }
        out.push_str(rest);
        out
    }
}

/// Replaces the rest of a line after a place where names stand without
/// quotation marks ([`UNQUOTED`]).
fn bare_names(line: &str) -> String {
    for before in UNQUOTED {
        if let Some(at) = line.find(before) {
            let names = at + before.len();
            if !line[names..].starts_with('"') {
                return format!("{}<name> …", &line[..names]);
            }
        }
    }
    line.to_owned()
}

/// Replaces the VM's name in a command a message suggests:
/// `` `avm console NAME` ``, `` `avm vm logs NAME --log serial` ``.
fn command_names(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find("`avm ") {
        let start = at + "`avm ".len();
        let command = &rest[start..];
        // `console NAME`, or `vm <what> NAME`.
        let words = if command.starts_with("console ") {
            1
        } else if command.starts_with("vm ") {
            2
        } else {
            0
        };
        let name = command
            .match_indices(' ')
            .nth(usize::max(words, 1) - 1)
            .map(|(i, _)| i + 1)
            .filter(|_| words > 0);
        let Some(name) = name else {
            out.push_str(&rest[..start]);
            rest = command;
            continue;
        };
        let len = command[name..]
            .find([' ', '`'])
            .unwrap_or(command.len() - name);
        let given = &command[name..name + len];
        out.push_str(&rest[..start + name]);
        out.push_str(if given.starts_with(['<', '-', '"']) {
            given
        } else {
            "<name>"
        });
        rest = &command[name + len..];
    }
    out.push_str(rest);
    out
}

/// After these, A-VM's errors have what a guest printed: the last lines of
/// its serial port, or what `tar`, `ssh` and the setup said in it. With a
/// second text, the output begins after that.
const GUEST_OUTPUT: [(&str, &str); 8] = [
    ("serial log:", ""),
    ("serial:", ""),
    ("in the guest: ", ""),
    ("the guest's setup failed:", ""),
    ("the guest's tar failed (", "):"),
    ("could not set the password of ", "):"),
    ("tar: ", ""),
    // The last line on `ssh`'s stderr can come from the guest's program.
    ("(ssh: ", ""),
];

/// `error` without what a guest printed.
pub fn without_guest_output(error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    let end = GUEST_OUTPUT
        .iter()
        .filter_map(|(marker, then)| {
            let end = lower.find(marker)? + marker.len();
            Some(end + lower[end..].find(then)? + then.len())
        })
        .min();
    match end {
        Some(end) if !error[end..].trim().is_empty() => {
            format!(
                "{} (what the guest printed is left out)",
                error[..end].trim_end()
            )
        }
        _ => error.to_owned(),
    }
}

/// `error` without a suite's findings, which quote what stands in it.
pub fn without_suite(error: &str) -> String {
    const FINDINGS: &str = "the suite is not valid:";
    match error.find(FINDINGS) {
        Some(at) => format!(
            "{} (its findings are left out)",
            &error[..at + FINDINGS.len()]
        ),
        None => error.to_owned(),
    }
}

#[derive(Debug, Clone)]
struct Section {
    title: String,
    lines: Vec<String>,
    /// The oldest lines may be left out.
    log: bool,
}

/// A report in sections, in the order they were added.
#[derive(Debug, Clone, Default)]
pub struct Report {
    sections: Vec<Section>,
}

impl Report {
    pub fn new() -> Report {
        Report::default()
    }

    /// A section that is always shown as a whole.
    pub fn facts(&mut self, title: &str, lines: Vec<String>) {
        self.section(title, lines, false);
    }

    /// A section with its newest lines at the end; its oldest go first when
    /// the report is too long.
    pub fn log(&mut self, title: &str, lines: Vec<String>) {
        self.section(title, lines, true);
    }

    fn section(&mut self, title: &str, lines: Vec<String>, log: bool) {
        self.sections.push(Section {
            title: title.to_owned(),
            lines,
            log,
        });
    }

    /// The report as text of at most `max_chars` characters.
    pub fn render(&self, max_chars: usize) -> String {
        let mut blocks: Vec<Vec<String>> = self
            .sections
            .iter()
            .map(|s| {
                s.lines
                    .iter()
                    .flat_map(|l| l.split('\n'))
                    .map(|l| {
                        let l = l.trim_end();
                        if s.log && l.chars().count() > MAX_LOG_LINE {
                            let cut: String = l.chars().take(MAX_LOG_LINE).collect();
                            format!("  {cut}…")
                        } else {
                            format!("  {l}")
                        }
                    })
                    .collect()
            })
            .collect();
        let chars = |lines: &[String]| lines.iter().map(|l| l.chars().count() + 1).sum::<usize>();
        let mut sizes: Vec<usize> = blocks.iter().map(|b| chars(b)).collect();
        let mut dropped = vec![0usize; blocks.len()];
        // Titles, blank lines, and room for the notes about left out lines.
        let fixed: usize = self
            .sections
            .iter()
            .map(|s| s.title.chars().count() + 2 + if s.log { 40 } else { 0 })
            .sum();
        while fixed + sizes.iter().sum::<usize>() > max_chars {
            let longest = (0..blocks.len())
                .filter(|&i| self.sections[i].log && dropped[i] < blocks[i].len())
                .max_by_key(|&i| sizes[i]);
            let Some(i) = longest else { break };
            sizes[i] -= blocks[i][dropped[i]].chars().count() + 1;
            dropped[i] += 1;
        }
        let mut out = String::new();
        for ((section, lines), dropped) in self.sections.iter().zip(&mut blocks).zip(dropped) {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&section.title);
            out.push('\n');
            if dropped > 0 {
                out.push_str(&format!("  ({dropped} older lines left out)\n"));
            }
            for line in lines.drain(..).skip(dropped) {
                out.push_str(line.trim_end());
                out.push('\n');
            }
        }
        if out.chars().count() > max_chars {
            out = out.chars().take(max_chars).collect();
        }
        out
    }
}

/// A size for people, rounded: `361.2 GiB`. `format_size` is exact and
/// writes odd sizes in bytes or KiB.
pub fn about_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Milliseconds since the epoch as `YYYY-MM-DD HH:MM:SS` UTC (proleptic
/// Gregorian; Howard Hinnant's days-to-civil algorithm).
pub fn utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(names: &[(&str, &str)]) -> Redactor {
        let mut r = Redactor::default();
        for (kind, name) in names {
            r.name(kind, name);
        }
        r
    }

    #[test]
    fn names_are_whole_words_of_any_length() {
        let r = named(&[("vm", "deb"), ("vm", "Shop_Server"), ("template", "test")]);
        for (text, want) in [
            ("VM deb ended", "VM vm-1 ended"),
            ("DEB, deb: (deb) [deb]", "vm-1, vm-1: (vm-1) [vm-1]"),
            ("ended with deb.", "ended with vm-1."),
            ("shop-server login:", "vm-2 login:"),
            ("root@SHOP_SERVER:~#", "root@vm-2:~#"),
            // Parts of other words stay.
            ("debian deb2 deb-2 my_deb", "debian deb2 deb-2 my_deb"),
            ("test.run of test", "test.run of template-1"),
            ("vm.test and x.deb.y", "vm.test and x.deb.y"),
        ] {
            assert_eq!(r.known(text), want, "{text}");
        }
    }

    #[test]
    fn a_name_keeps_its_placeholder_and_kinds_count_on_their_own() {
        let mut r = Redactor::default();
        assert_eq!(r.name("vm", "a"), "vm-1");
        assert_eq!(r.name("vm", "longer"), "vm-2");
        assert_eq!(r.name("vm", "A"), "vm-1");
        assert_eq!(r.name("template", "t"), "template-1");
        assert_eq!(r.name("vm", "c"), "vm-3");
        // The longest name wins where one begins like another.
        r.name("suite", "nightly build");
        r.name("suite", "nightly");
        assert_eq!(r.known("nightly build, nightly"), "suite-1, suite-2");
        // A placeholder is not replaced again.
        r.name("iso", "vm");
        assert_eq!(r.known("a vm"), "vm-1 iso-1");
    }

    #[test]
    fn the_account_and_the_computer_are_found_next_to_dots_and_hyphens() {
        let mut r = Redactor::default();
        r.user("Jürgen Groß");
        r.user("max");
        r.computer("DESKTOP-AB12");
        assert_eq!(
            r.known("desktop-ab12.fritz.box max-pc JÜRGEN GROß's Maxim"),
            "<computer>.fritz.box <user>-pc <user>'s Maxim"
        );
    }

    #[test]
    fn the_home_directory_is_found_in_every_spelling() {
        let mut r = Redactor::default();
        r.home(r"C:\Users\Max Muster");
        r.user("Max Muster");
        for (text, want) in [
            (r"C:\Users\Max Muster\x.iso", r"~\x.iso"),
            (r"\\?\c:\users\max muster\x", r"\\?\~\x"),
            (
                r#"{"file": "C:\\Users\\Max Muster\\x"}"#,
                r#"{"file": "~\\x"}"#,
            ),
            ("C:/Users/Max Muster", "~"),
            // Another account, and the short form of this one.
            (r"C:\Users\Max Muster2\x", r"C:\Users\<user> Muster2\x"),
            (r"C:\Users\MAXMUS~1\AppData", r"C:\Users\<user>\AppData"),
            (r"C:\Users\Public\x", r"C:\Users\Public\x"),
            (r"E:\Projects\x", r"E:\Projects\x"),
        ] {
            assert_eq!(r.known(text), want, "{text}");
        }
        let mut r = Redactor::default();
        r.home("/home/max");
        assert_eq!(
            r.known("/home/max/a /home/maxim/b file=/home/max"),
            "~/a /home/<user>/b file=~"
        );
        // A home without a name of its own replaces nothing.
        let mut r = Redactor::default();
        r.home("/");
        assert_eq!(r.known("/usr/bin"), "/usr/bin");
    }

    #[test]
    fn secrets_and_keys_never_stay() {
        let mut r = Redactor::default();
        r.secret("live");
        r.secret("ab");
        assert_eq!(r.known("user/live, alive"), "user/<secret>, a<secret>");
        assert_eq!(r.known("ab, about"), "<secret>, about");
        let token = "0123456789abcdef".repeat(4);
        assert_eq!(
            r.known(&format!("http://127.0.0.1:4711/{token}/?app")),
            "http://127.0.0.1:4711/<key>/?app"
        );
        let key = "AAAAC3NzaC1lZDI1NTE5AAAAIJ/x+Yz0123456789abcdefGHIJKLMNOPqrst";
        assert_eq!(
            r.known(&format!("ssh-ed25519 {key} x")),
            "ssh-ed25519 <key> x"
        );
        // A-VM's ids stay: they join a report's lines and say nothing.
        let id = "0a1b2c3d0a1b4c3d8e9f0a1b2c3d4e5f";
        assert_eq!(r.known(id), id);
        let path = "/usr/lib/x86/64/firmware/edk2/ovmf/code/secure/vars";
        assert_eq!(r.known(path), path);
    }

    #[test]
    fn quoted_names_are_replaced_even_when_nobody_knows_them() {
        let r = named(&[("vm", "deb")]);
        for (text, want) in [
            (r#"no VM named "Customer A""#, r#"no VM named "<name>""#),
            (r#"VM "deb" uses "x""#, r#"VM "vm-1" uses "<name>""#),
            (r#"a "b\"c" d"#, r#"a "<name>" d"#),
            // Cut in the middle of the name.
            (r#"no VM named "Custo"#, r#"no VM named "<name>"#),
            ("no quotes", "no quotes"),
            ("x \"y\nz\" w", "x \"<name>\nz\"<name>"),
        ] {
            assert_eq!(r.message(text), want, "{text}");
        }
    }

    #[test]
    fn names_without_quotation_marks_are_found_where_messages_have_them() {
        let r = named(&[("vm", "deb")]);
        for (text, want) in [
            (
                "avmd[1]: console session of VM old one ended after 2 s",
                "avmd[1]: console session of VM <name> …",
            ),
            (
                "console session of VM \"old\" ended after 2 s",
                "console session of VM \"<name>\" ended after 2 s",
            ),
            (
                "run 1 kept VM(s) a, b; delete them",
                "run 1 kept VM(s) <name> …",
            ),
            (
                "see `avm vm logs old --log serial` and `avm console old`; `avm doctor`",
                "see `avm vm logs <name> --log serial` and `avm console <name>`; `avm doctor`",
            ),
            ("(`avm vm delete <vm>`)", "(`avm vm delete <vm>`)"),
            ("`avm vm`", "`avm vm`"),
        ] {
            assert_eq!(r.message(text), want, "{text}");
        }
    }

    #[test]
    fn guest_output_is_cut_from_errors() {
        assert_eq!(
            without_guest_output("did not power off; last screen: x; serial log:\nsecret\nmore"),
            "did not power off; last screen: x; serial log: (what the guest printed is left out)"
        );
        assert_eq!(
            without_guest_output("no SSH server. Serial log:\nx"),
            "no SSH server. Serial log: (what the guest printed is left out)"
        );
        assert_eq!(
            without_guest_output("why; serial:\nx"),
            "why; serial: (what the guest printed is left out)"
        );
        for (error, want) in [
            (
                "the guest's tar failed (exit code 2): tar: Contract.pdf: Cannot stat",
                "the guest's tar failed (exit code 2):",
            ),
            ("tar: Contract.pdf: Cannot stat", "tar:"),
            (
                "the guest of VM \"a\" could not set the password of \"b\" (exit code 1): x",
                "the guest of VM \"a\" could not set the password of \"b\" (exit code 1):",
            ),
            (
                "the guest refused A-VM's key (ssh: mueller@127.0.0.1: Permission denied)",
                "the guest refused A-VM's key (ssh:",
            ),
            ("the guest's setup failed: x y", "the guest's setup failed:"),
        ] {
            let want = format!("{want} (what the guest printed is left out)");
            assert_eq!(without_guest_output(error), want);
        }
        for whole in [
            "no space left",
            "ended; serial log:\n",
            "the guest's tar failed (exit code 2)",
        ] {
            assert_eq!(without_guest_output(whole), whole);
        }
    }

    #[test]
    fn an_account_that_names_nobody_stays() {
        let mut r = Redactor::default();
        r.home("/home/avm");
        r.user("avm");
        assert_eq!(
            r.message("/home/avm/x: Usage: avm [OPTIONS]"),
            "~/x: Usage: avm [OPTIONS]"
        );
    }

    #[test]
    fn a_suite_s_findings_are_cut() {
        assert_eq!(
            without_suite("the suite is not valid: unknown field `customer_token`"),
            "the suite is not valid: (its findings are left out)"
        );
        assert_eq!(without_suite("no such file"), "no such file");
    }

    #[test]
    fn a_long_report_loses_its_oldest_log_lines() {
        let mut r = Report::new();
        r.facts("Host", vec!["windows".into()]);
        r.log("Short", vec!["a".into(), "b".into()]);
        r.log("Long", (0..5000).map(|i| format!("line {i}")).collect());
        let text = r.render(2000);
        assert!(text.chars().count() <= 2000);
        assert!(text.starts_with("Host\n  windows\n\nShort\n  a\n  b\n\nLong\n  ("));
        assert!(text.contains(" older lines left out)\n"));
        assert!(text.ends_with("  line 4999\n"));
        // Nothing is said when nothing is missing.
        assert!(!r.render(1_000_000).contains("left out"));
        // Facts alone may not break the limit either.
        let mut r = Report::new();
        r.facts("Host", vec!["ä".repeat(500)]);
        assert_eq!(r.render(100).chars().count(), 100);
    }

    #[test]
    fn long_lines_of_a_log_are_cut_and_line_breaks_are_indented() {
        let mut r = Report::new();
        r.log("Log", vec!["x".repeat(2 * MAX_LOG_LINE), "a\nb".into()]);
        let text = r.render(MAX_REPORT_CHARS);
        assert!(text.contains(&format!("  {}…\n", "x".repeat(MAX_LOG_LINE))));
        assert!(text.ends_with("  a\n  b\n"));
    }

    #[test]
    fn sizes_are_rounded() {
        assert_eq!(about_size(0), "0 B");
        assert_eq!(about_size(1536), "1.5 KiB");
        assert_eq!(about_size(387_844_771_840), "361.2 GiB");
        assert_eq!(about_size(u64::MAX), "16777216.0 TiB");
    }

    #[test]
    fn times_are_utc() {
        assert_eq!(utc(0), "1970-01-01 00:00:00");
        assert_eq!(utc(951_782_400_000), "2000-02-29 00:00:00");
        assert_eq!(utc(1_797_081_045_000), "2026-12-12 13:10:45");
    }
}
