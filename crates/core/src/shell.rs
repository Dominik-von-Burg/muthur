//! Reads a POSIX shell command line as far as the guard needs it to see what a program would be given: the arguments of
//! every command in it, with line breaks kept. Not a shell: nothing is expanded, and an odd line is read as well as it goes.

/// One command of a command line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    /// The program as it was typed (`tool`, `C:/x/tool.exe`).
    pub program: String,
    /// Started through `command`, `env`, `nohup` or `exec`: a shell function of that name is not used.
    pub direct: bool,
    pub args: Vec<Arg>,
    /// The files its output is redirected into (`> file`, `2>> file`; not `2>&1`). `program` is empty when only these are written.
    pub writes: Vec<Arg>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Arg {
    pub text: String,
    /// It holds a line break, written out or as `$'\n'`.
    pub line_break: bool,
    /// The shell fills in part of it (`$x`, `$(...)`), so nobody can tell from here whether it holds a line break.
    pub computed: bool,
}

/// Every command of the line, also those inside `$(...)`. The body of a here-document is input, not commands.
pub fn calls(line: &str) -> Vec<Call> {
    let mut r = Reader { c: line.replace("\r\n", "\n").chars().collect(), ..Default::default() };
    r.read();
    r.out
}

#[derive(Default)]
struct Reader {
    c: Vec<char>,
    i: usize,
    word: Option<Arg>,
    words: Vec<Arg>,
    writes: Vec<Arg>,
    /// The next word is where output goes.
    redirect: bool,
    /// End words of the here-documents that start after this line; true: `<<-`, its end may be indented with tabs.
    docs: Vec<(String, bool)>,
    out: Vec<Call>,
}

impl Reader {
    fn at(&self, n: usize) -> Option<char> {
        self.c.get(self.i + n).copied()
    }
    fn arg(&mut self) -> &mut Arg {
        self.word.get_or_insert_with(Arg::default)
    }
    fn push(&mut self, ch: char) {
        let a = self.arg();
        a.text.push(ch);
        a.line_break |= ch == '\n';
    }
    fn end_word(&mut self) {
        let Some(word) = self.word.take() else { return };
        if std::mem::take(&mut self.redirect) {
            self.writes.push(word);
        } else {
            self.words.push(word);
        }
    }
    fn end_call(&mut self) {
        self.end_word();
        // `>(cmd)` writes into a command, which is read by itself
        self.redirect = false;
        let writes = std::mem::take(&mut self.writes);
        let mut words = std::mem::take(&mut self.words).into_iter().peekable();
        let mut direct = false;
        while let Some(w) = words.peek() {
            let assignment = w.text.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
            let wrapper = matches!(w.text.as_str(), "command" | "env" | "nohup" | "exec");
            if !(assignment || wrapper || matches!(w.text.as_str(), "time" | "!" | "{" | "then" | "do" | "else" | "if" | "while" | "until" | "elif")) {
                break;
            }
            direct |= wrapper;
            words.next();
        }
        let program = words.next().map(|w| w.text);
        if program.is_some() || !writes.is_empty() {
            self.out.push(Call { program: program.unwrap_or_default(), direct, args: words.collect(), writes });
        }
    }

    fn read(&mut self) {
        while let Some(ch) = self.at(0) {
            self.i += 1;
            match ch {
                '\'' => self.single(),
                '"' => self.double(),
                '$' if self.at(0) == Some('\'') => {
                    self.i += 1;
                    self.ansi();
                }
                '$' | '`' => self.expansion(ch),
                '\\' => {
                    // an escaped line end joins two lines
                    if let Some(n) = self.at(0) {
                        self.i += 1;
                        if n != '\n' {
                            self.push(n);
                        }
                    }
                }
                '#' if self.word.is_none() => {
                    while self.at(0).is_some_and(|c| c != '\n') {
                        self.i += 1;
                    }
                }
                // `<<<` gives a text, not a document
                '<' if self.at(0) == Some('<') && self.at(1) == Some('<') => {
                    self.end_word();
                    self.i += 2;
                }
                '<' if self.at(0) == Some('<') => {
                    self.end_word();
                    self.i += 1;
                    self.here_doc();
                }
                // input: the file is a word of the command
                '<' => self.end_word(),
                '>' => self.output(),
                '\n' => {
                    self.end_call();
                    self.skip_docs();
                }
                ';' | '|' | '&' | '(' | ')' => self.end_call(),
                c if c.is_whitespace() => self.end_word(),
                c => self.push(c),
            }
        }
        self.end_call();
    }

    /// After a `>`: the number before it is a file descriptor, and `>&2` writes to one.
    fn output(&mut self) {
        if self.word.as_ref().is_some_and(|w| w.text.chars().all(|c| c.is_ascii_digit())) {
            self.word = None;
        }
        self.end_word();
        while self.at(0).is_some_and(|c| c == '>' || c == '|') {
            self.i += 1;
        }
        if self.at(0) == Some('&') {
            self.i += 1;
            if self.at(0).is_some_and(|c| c.is_ascii_digit() || c == '-') {
                while self.at(0).is_some_and(|c| c.is_ascii_digit() || c == '-') {
                    self.i += 1;
                }
                return;
            }
        }
        self.redirect = true;
    }

    fn single(&mut self) {
        self.arg();
        while let Some(c) = self.at(0) {
            self.i += 1;
            if c == '\'' {
                break;
            }
            self.push(c);
        }
    }

    fn double(&mut self) {
        self.arg();
        while let Some(c) = self.at(0) {
            self.i += 1;
            match c {
                '"' => break,
                '\\' => {
                    if let Some(n) = self.at(0) {
                        self.i += 1;
                        match n {
                            '\n' => {}
                            '"' | '\\' | '$' | '`' => self.push(n),
                            n => {
                                self.push('\\');
                                self.push(n);
                            }
                        }
                    }
                }
                '$' | '`' => self.expansion(c),
                c => self.push(c),
            }
        }
    }

    /// `$'...'`
    fn ansi(&mut self) {
        self.arg();
        while let Some(c) = self.at(0) {
            self.i += 1;
            match c {
                '\'' => break,
                '\\' => {
                    let n = self.at(0);
                    self.i += 1;
                    match n {
                        Some('n') => self.push('\n'),
                        Some(n) => self.push(n),
                        None => {}
                    }
                }
                c => self.push(c),
            }
        }
    }

    /// After a `$` or a backtick: `$name`, `${...}`, `$(...)`, `` `...` ``. The commands inside are read too.
    fn expansion(&mut self, opened: char) {
        let next = self.at(0);
        let (open, close) = match (opened, next) {
            ('`', _) => ('`', '`'),
            (_, Some('(')) => ('(', ')'),
            (_, Some('{')) => ('{', '}'),
            (_, Some(c)) if c.is_ascii_alphanumeric() || "_@*?#!".contains(c) => {
                self.arg().computed = true;
                return self.push('$');
            }
            _ => return self.push('$'),
        };
        if opened == '$' {
            self.i += 1;
        }
        let (start, mut depth) = (self.i, 1);
        while let Some(c) = self.at(0) {
            self.i += 1;
            if c == close {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            } else if c == open {
                depth += 1;
            }
        }
        let end = if depth == 0 { self.i - 1 } else { self.i };
        let inner: String = self.c[start..end].iter().collect();
        let a = self.arg();
        a.computed = true;
        // a text written out inside (`$(cat <<'EOF' ...`)
        a.line_break |= inner.trim().contains('\n');
        if open != '{' {
            self.out.extend(calls(&inner));
        }
    }

    fn here_doc(&mut self) {
        let tabs = self.at(0) == Some('-');
        if tabs {
            self.i += 1;
        }
        while self.at(0).is_some_and(|c| c == ' ' || c == '\t') {
            self.i += 1;
        }
        let mut end = String::new();
        while let Some(c) = self.at(0).filter(|c| !c.is_whitespace() && !";|&()<>".contains(*c)) {
            self.i += 1;
            if !"'\"\\".contains(c) {
                end.push(c);
            }
        }
        if !end.is_empty() {
            self.docs.push((end, tabs));
        }
    }

    fn skip_docs(&mut self) {
        for (end, tabs) in std::mem::take(&mut self.docs) {
            while self.i < self.c.len() {
                let line: String = self.c[self.i..].iter().take_while(|c| **c != '\n').collect();
                self.i = (self.i + line.chars().count() + 1).min(self.c.len());
                let line = if tabs { line.trim_start_matches('\t') } else { &line };
                if line == end {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arg(line: &str) -> Arg {
        let c = calls(line);
        let last = c.last().unwrap();
        assert_eq!((last.program.as_str(), last.args.len()), ("x", 1), "{line:?}: {c:?}");
        last.args[0].clone()
    }

    #[test]
    fn a_line_break_inside_an_argument_is_seen_however_it_is_quoted() {
        for line in [
            "x \"a\nb\"",
            "x 'a\nb'",
            "x $'a\\nb'",
            "x \"it's\nb\"",
            "x \"a \\\"b\nc\\\" d\"",
            "x 'say \"a\nb'",
            "x \"a\r\nb\"",
            "x --note=\"a\nb\"",
            "x \"$(cat <<'EOF'\none (1)\ntwo \"it's\"\nEOF\n)\"",
        ] {
            assert!(arg(line).line_break, "{line:?}");
        }
        for line in ["x \"a\\nb\"", "x 'a\\nb'", "x a\\\nb", "x \"a\\\nb\"", "x \"a b\"", "x $'a\\tb'"] {
            assert!(!arg(line).line_break, "{line:?}");
        }
    }

    #[test]
    fn what_the_shell_fills_in_is_marked() {
        for line in ["x \"$text\"", "x \"$(cat f)\"", "x \"`cat f`\"", "x ${t}"] {
            assert!(arg(line).computed, "{line:?}");
        }
        for line in ["x '$text'", "x \"\\$text\"", "x \"5 $\""] {
            assert!(!arg(line).computed, "{line:?}");
        }
    }

    #[test]
    fn where_output_goes_is_no_argument() {
        let read = |l: &str| {
            let text = |a: &[Arg]| a.iter().map(|a| a.text.clone()).collect::<Vec<_>>().join(",");
            calls(l).iter().map(|c| format!("{}({})>{}", c.program, text(&c.args), text(&c.writes))).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(read("x a>f"), "x(a)>f");
        assert_eq!(read("x 2>&1 >>'a b' <in"), "x(in)>a b");
        assert_eq!(read("x 2>/dev/null | y >&2"), "x()>/dev/null y()>");
        assert_eq!(read("x &>f"), "x()> ()>f");
        assert_eq!(read("x '>' \"a>b\" \\> c"), "x(>,a>b,>,c)>");
        assert_eq!(read("x >(y z)"), "x()> y(z)>");
    }

    #[test]
    fn every_command_is_found_and_input_is_not_one() {
        let programs = |l: &str| calls(l).into_iter().map(|c| format!("{}{}", c.program, if c.direct { "!" } else { "" })).collect::<Vec<_>>().join(" ");
        assert_eq!(programs("cd /w && A=1 x a; command y b | env B=2 z\n# x\nw"), "cd x y! z! w");
        assert_eq!(programs("id=$(x a)"), "x");
        assert_eq!(programs("if true; then x a; fi"), "true x fi");
        assert_eq!(programs("x -f - <<'EOF'\ny \"it's\nEOF\nz"), "x z");
        assert_eq!(programs("x <<-A <<B\n1\n\tA\n2\nB\nz"), "x z");
        assert_eq!(programs("x <<< \"a\nb\"\nz"), "x z");
        assert_eq!(programs(""), "");
        assert_eq!(programs("x \"open $(y"), "y x");
    }
}
