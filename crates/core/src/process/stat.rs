//! `/proc/<pid>/stat`, one line about a process.

#[derive(Debug, PartialEq)]
pub struct Stat {
    pub parent: u32,
    /// The process that began its session: for the programs of a terminal, the one the terminal was opened for.
    pub session: u32,
    /// Clock ticks from the start of the system.
    pub started: u64,
    /// It ended and only waits for its parent to take note.
    pub over: bool,
}

pub fn parse(line: &str) -> Option<Stat> {
    // the name comes second, in brackets, and may itself hold spaces and brackets
    let rest: Vec<&str> = line[line.rfind(')')? + 1..].split_whitespace().collect();
    Some(Stat { over: matches!(*rest.first()?, "Z" | "X" | "x"), parent: rest.get(1)?.parse().ok()?, session: rest.get(3)?.parse().ok()?, started: rest.get(19)?.parse().ok()? })
}

/// A start that is not the same after a restart of the system: the ticks begin anew then, and so do the process ids. In one run
/// of the system a later start is a larger number. Never 0.
pub fn since(boot: &str, ticks: u64) -> u64 {
    const TICKS: u32 = 40;
    let run = boot.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3));
    // spread every letter over the whole number: only its upper part is kept
    let run = (run ^ run >> 32).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    ((run >> 42) | 1 << 22) << TICKS | ticks & ((1 << TICKS) - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_read_whatever_the_program_is_called() {
        let line = |name: &str, state: &str| format!("4242 ({name}) {state} 17 4242 4200 34816 4242 4194304 1 2 3 4 5 6 7 8 20 0 1 0 987654 1000 200");
        let s = Stat { parent: 17, session: 4200, started: 987_654, over: false };
        for name in ["mu", "tmux: server", "a) R 1 1 1 (b"] {
            assert_eq!(parse(&line(name, "S")).as_ref(), Some(&s), "{name}");
        }
        assert_eq!(parse(&line("mu", "Z")), Some(Stat { over: true, ..s }));
        for broken in ["", "4242 (mu", "4242 (mu) S 17", "4242 (mu) S x 1 1"] {
            assert_eq!(parse(broken), None, "{broken}");
        }
    }

    #[test]
    fn starts_are_in_order_within_one_run_and_differ_between_runs() {
        assert!(since("a", 0) > 0 && since("a", 6) > since("a", 5));
        assert_ne!(since("a", 5), since("b", 5));
        assert_eq!(since("a", 5), since("a", 5));
    }
}
