//! Word count and reading time for the status label. Pure `&str` logic.

/// Average adult reading speed used for the estimate.
const WORDS_PER_MINUTE: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub words: usize,
    pub minutes: usize,
}

/// Count words the way a reader would: Markdown syntax itself (`#`, fences,
/// table rules, bullets) does not count, text inside code does.
pub fn compute(text: &str) -> Stats {
    let mut words = 0;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("```") || t.starts_with("~~~") {
            continue;
        }
        words += t
            .split_whitespace()
            .filter(|w| w.chars().any(char::is_alphanumeric))
            .count();
    }
    Stats {
        words,
        minutes: words.div_ceil(WORDS_PER_MINUTE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_words_and_ignores_syntax() {
        let s = compute(
            "# Title here\n\n- one two\n\n```rust\nlet x = 1;\n```\n\n| a | b |\n| --- | --- |\n",
        );
        // Title here (2) + one two (2) + let x 1 (3, `=` has no letters) + a b (2)
        assert_eq!(s.words, 9);
    }

    #[test]
    fn reading_time_rounds_up() {
        assert_eq!(compute("").minutes, 0);
        assert_eq!(compute("word").minutes, 1);
        assert_eq!(compute(&"w ".repeat(200)).minutes, 1);
        assert_eq!(compute(&"w ".repeat(201)).minutes, 2);
    }

    #[test]
    fn umlauts_and_punctuation() {
        assert_eq!(compute("Größe — und Maß!").words, 3);
    }
}
