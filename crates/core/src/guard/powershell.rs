//! Reads the one form of a PowerShell command line that MUTHUR's session may use: one command of plain words. It is a list of
//! what is understood, not of what is dangerous: anything else is not read, and the guard refuses it.
//!
//! What it returns is what the program gets, in Windows PowerShell 5.1 and in PowerShell 7. So there is no line break, `;`, `&`,
//! `|`, `$`, `(`, `{`, `,`, `@`, `#`, `%`, `` ` ``, redirection or typographic quote outside a text, and in a text no quote and
//! nothing PowerShell fills in.

/// What cmd.exe reads in an argument. A program may be a `.cmd` file there (npm installs such ones).
pub const CMD_READS: [char; 7] = ['&', '|', '<', '>', '^', '%', '!'];

/// The words of the command, its program first and with forward slashes. None: not a line this understands.
pub fn command(line: &str) -> Option<Vec<String>> {
    let mut rest = line.trim_matches([' ', '\r', '\n']);
    let mut words: Vec<String> = vec![];
    while !rest.is_empty() {
        let first = rest.chars().next()?;
        // a text in quotes in the place of the program is not run, only printed
        let (word, after) = if matches!(first, '\'' | '"') && !words.is_empty() {
            let (text, after) = rest[1..].split_once(first)?;
            (text.chars().all(|c| in_text(c, first)).then_some(text)?, after)
        } else {
            let (bare, after) = rest.split_at(rest.find(' ').unwrap_or(rest.len()));
            (is_bare(bare).then_some(bare)?, after)
        };
        // Windows PowerShell 5.1 leaves out an empty argument, a backslash at the end takes the quote after it along, and `--%` in
        // quotes still ends PowerShell's own reading
        if word.is_empty() || word.ends_with('\\') || word.starts_with("--%") {
            return None;
        }
        words.push(word.to_string());
        rest = after;
        if !rest.is_empty() {
            rest = rest.strip_prefix(' ')?.trim_start_matches(' ');
        }
    }
    let program = words.first_mut()?;
    *program = program.replace('\\', "/");
    Some(words)
}

/// A word without quotes that means itself.
fn is_bare(w: &str) -> bool {
    let plain = |w: &str, more: &str| w.chars().all(|c| c.is_ascii_alphanumeric() || more.contains(c));
    if let Some(option) = w.strip_prefix("--") {
        return option.starts_with(|c: char| c.is_ascii_alphabetic()) && plain(option, "-_./\\:=+");
    }
    match w.strip_prefix('-') {
        // `-a.b` and `-a:b` can reach a program as two words
        Some(option) => !option.is_empty() && plain(option, ""),
        None => plain(w, "-_./\\:=+"),
    }
}

fn in_text(c: char, quote: char) -> bool {
    match c {
        '$' | '`' => quote == '\'',
        '\'' | '"' => false,
        // letters and digits of every language, and dashes; typographic quotes end a text and are none of these
        _ => c == ' ' || c.is_ascii_punctuation() || c.is_alphanumeric() || matches!(c, '–' | '—' | '…' | '€'),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_words_are_read_as_the_program_gets_them() {
        for (line, words) in [
            ("skills/mu/mu.exe status", vec!["skills/mu/mu.exe", "status"]),
            ("skills\\mu\\mu.exe agent  list --json \n", vec!["skills/mu/mu.exe", "agent", "list", "--json"]),
            ("gh pr view 3 -R acme/my.app --json=title", vec!["gh", "pr", "view", "3", "-R", "acme/my.app", "--json=title"]),
            ("git -C C:\\w\\p log -n5", vec!["git", "-C", "C:\\w\\p", "log", "-n5"]),
            ("mu respond r1 --text 'Ja, für $5 – & mehr; \\n `x` (so)' -x \"a b\"", vec!["mu", "respond", "r1", "--text", "Ja, für $5 – & mehr; \\n `x` (so)", "-x", "a b"]),
        ] {
            assert_eq!(command(line), Some(words.into_iter().map(String::from).collect()), "{line}");
        }
    }

    #[test]
    fn everything_else_is_not_read() {
        for line in [
            // more than one command, or none
            "",
            " ",
            "mu a\nmu b",
            "mu a\r\nb",
            "mu a;mu b",
            "mu a; mu b",
            "mu a && mu b",
            "mu a || mu b",
            "mu a | mu b",
            "mu a & mu b",
            "& mu a",
            "mu a > b",
            "mu a>b",
            "mu a 2>&1",
            "mu < a",
            // what PowerShell fills in or reads itself
            "mu $x",
            "mu $(x)",
            "mu (x)",
            "mu {x}",
            "mu @x",
            "mu @(1)",
            "mu a,b",
            "mu a, b",
            "mu a #b",
            "mu #b",
            "mu `a",
            "mu a`",
            "mu a `\nb",
            "mu --% a",
            "mu '--%' a",
            "mu \"--%\" a",
            "mu % a",
            "% a",
            "mu %x%",
            "mu *",
            "mu a?",
            "mu [a]",
            "mu ~",
            "mu !x",
            "mu ^x",
            "mu a\tb",
            // options that do not arrive as they are written
            "mu -- a",
            "mu - a",
            "mu --",
            "mu ---a",
            "mu -a.b",
            "mu -a:b",
            "mu -a=b",
            // quotes
            "\"C:/x/mu.exe\" a",
            "'mu' a",
            "mu 'a",
            "mu a'",
            "mu a'b'",
            "mu 'a'b",
            "mu 'a''b'",
            "mu 'a'\"b\"",
            "mu \"a",
            "mu \"a\"\"b\"",
            "mu \"$x\"",
            "mu \"$(x)\"",
            "mu \"a`\"b\"",
            "mu --a='b'",
            "mu --a=\"b\"",
            "mu ''",
            "mu \"\"",
            "mu 'a\"b'",
            "mu \"a'b\"",
            "mu 'a\\'",
            "mu C:\\x\\",
            "mu 'a\nb'",
            "mu 'a\tb'",
            "mu 'a\0b'",
            // typographic quotes and dashes, and spaces that are none of ours
            "mu ‘a’",
            "mu “a”",
            "mu 'a’b'",
            "mu \"a”b\"",
            "mu 'a‚b'",
            "mu –a",
            "mu —a",
            "mu a\u{a0}b",
            "mu 'a\u{2028}b'",
            "mu é",
        ] {
            assert_eq!(command(line), None, "{line:?}");
        }
    }
}
