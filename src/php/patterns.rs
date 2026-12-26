//! Changes to regular expressions of PCRE, as they stand in a text of PHP. The same changes as in
//! `typescript::regex`, and each flag goes away. No parser of PCRE is at hand, and none is
//! needed: a change only takes something whole away or turns one letter around.

use std::collections::HashSet;

/// A character of the pattern, and the part of the source that stands for it.
#[derive(Debug, Clone, Copy)]
struct Letter {
    is: char,
    start: usize,
    end: usize,
}

/// `literal` is a text as in the source, with its quotes. What comes back are such texts, one
/// for each change, in the order of the source. Nothing comes back for what is no pattern.
pub fn changes(literal: &str) -> Vec<String> {
    let Some(letters) = letters(literal) else {
        return Vec::new();
    };
    let Some((inside, flags)) = split(&letters) else {
        return Vec::new();
    };
    let is_extended = flags.iter().any(|flag| flag.is == 'x');
    let mut finder = Finder {
        all: inside,
        at: 0,
        is_extended,
        branch: Branch::default(),
        edits: Vec::new(),
    };
    finder.pattern();
    let mut edits = finder.edits;
    let stays = |flag: &&Letter| flag.is == 'u' && needs_unicode(inside);
    let flags = flags.iter().filter(|flag| !stays(flag));
    edits.extend(flags.map(|flag| (flag.start, flag.end, "")));
    edits.sort_by_key(|(start, ..)| *start);
    let mut seen = HashSet::new();
    (edits.into_iter())
        .map(|(start, end, text)| {
            let (before, after) = (&literal[..start], &literal[end..]);
            // `\1+2` without its `+` is not `\12`, which is another back reference.
            let joins = text.is_empty() && ends_in_reference(before) && starts_with_digit(after);
            let text = if joins { "(?:)" } else { text };
            (before, text, after)
        })
        // Between double quotes a `$` can become the start of a variable.
        .filter(|(before, text, after)| {
            !(literal.ends_with('"') && text.is_empty() && makes_variable(before, after))
        })
        .map(|(before, text, after)| format!("{before}{text}{after}"))
        // Taking an alternative away can give what emptying another one gives.
        .filter(|changed| seen.insert(changed.clone()))
        .collect()
}

fn starts_with_digit(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_digit())
}

/// Whether `text` ends in a backslash with digits.
fn ends_in_reference(text: &str) -> bool {
    let before = text.trim_end_matches(|c: char| c.is_ascii_digit());
    before.len() < text.len() && before.ends_with('\\')
}

fn makes_variable(before: &str, after: &str) -> bool {
    let is_name = |c: char| c.is_alphabetic() || c == '_' || c == '{';
    before.ends_with('$') && after.starts_with(is_name)
        || before.ends_with('{') && after.starts_with('$')
}

/// What the text says, letter by letter.
fn letters(literal: &str) -> Option<Vec<Letter>> {
    let quote = literal.chars().next_back()?;
    let open = literal.find(quote)?;
    let end = literal.len() - 1;
    let mut at = open + 1;
    let mut letters = Vec::new();
    while at < end {
        let rest = &literal[at..end];
        let first = rest.chars().next()?;
        let escape = (first == '\\')
            .then(|| {
                if quote == '"' {
                    escape(rest)
                } else {
                    plain_escape(rest)
                }
            })
            .flatten();
        let (is, length) = escape.unwrap_or((first, first.len_utf8()));
        letters.push(Letter {
            is,
            start: at,
            end: at + length,
        });
        at += length;
    }
    Some(letters)
}

/// Between single quotes.
fn plain_escape(text: &str) -> Option<(char, usize)> {
    let next = text[1..].chars().next()?;
    matches!(next, '\\' | '\'').then_some((next, 2))
}

fn escape(text: &str) -> Option<(char, usize)> {
    let next = text[1..].chars().next()?;
    let number = |from: usize, digits: usize, base: u32| {
        let digits = (text[from..].chars().take(digits))
            .take_while(|c| c.is_digit(base))
            .count();
        let value = u32::from_str_radix(&text[from..from + digits], base).ok()?;
        Some((char::from_u32(value & 0xff)?, from + digits))
    };
    match next {
        '\\' | '$' | '"' => Some((next, 2)),
        'n' => Some(('\n', 2)),
        't' => Some(('\t', 2)),
        'r' => Some(('\r', 2)),
        'v' => Some(('\u{b}', 2)),
        'e' => Some(('\u{1b}', 2)),
        'f' => Some(('\u{c}', 2)),
        'x' => number(2, 2, 16),
        'u' => {
            let digits = text[2..].strip_prefix('{')?.split_once('}')?.0;
            let value = u32::from_str_radix(digits, 16).ok()?;
            Some((char::from_u32(value)?, digits.len() + 4))
        }
        '0'..='7' => number(1, 3, 8),
        _ => None,
    }
}

/// What stands between the delimiters, and the flags.
fn split(letters: &[Letter]) -> Option<(&[Letter], &[Letter])> {
    let open = letters.iter().position(|l| !l.is.is_whitespace())?;
    let close = match letters[open].is {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '<' => '>',
        c if c.is_ascii_punctuation() && c != '\\' => c,
        _ => return None,
    };
    let end = letters.iter().rposition(|l| l.is == close)?;
    let flags = &letters[end + 1..];
    let are_flags = flags
        .iter()
        .all(|l| l.is.is_ascii_alphabetic() || matches!(l.is, '\n' | '\r' | ' '));
    if end <= open || !are_flags {
        return None;
    }
    let blank = flags.iter().take_while(|l| l.is.is_whitespace()).count();
    Some((&letters[open + 1..end], flags[blank..].trim_blank()))
}

/// Whether PCRE refuses a pattern without the flag `u`: it names a character that is no byte.
fn needs_unicode(letters: &[Letter]) -> bool {
    let mut at = 0;
    while at < letters.len() {
        if letters[at].is != '\\' {
            at += 1;
            continue;
        }
        let name: String = letters[at + 1..].iter().take(3).map(|l| l.is).collect();
        let digits = letters[at + 1..].iter().skip(2).map(|l| l.is);
        let digits: String = digits.take_while(char::is_ascii_hexdigit).collect();
        let radix = if name.starts_with("x{") { 16 } else { 8 };
        let is_number = name.starts_with("x{") || name.starts_with("o{");
        if name == "N{U"
            || (is_number && u32::from_str_radix(&digits, radix).is_ok_and(|n| n > 255))
        {
            return true;
        }
        at += 2;
    }
    false
}

trait TrimBlank {
    fn trim_blank(&self) -> &Self;
}

impl TrimBlank for [Letter] {
    fn trim_blank(&self) -> &Self {
        let blank = (self.iter().rev())
            .take_while(|l| l.is.is_whitespace())
            .count();
        &self[..self.len() - blank]
    }
}

/// The alternative that the finder is in.
#[derive(Debug, Clone, Copy, Default)]
struct Branch {
    /// Where it starts.
    start: usize,
    /// Whether a bar stands before it.
    follows: bool,
}

struct Finder<'l> {
    all: &'l [Letter],
    at: usize,
    is_extended: bool,
    branch: Branch,
    edits: Vec<(usize, usize, &'static str)>,
}

impl Finder<'_> {
    fn letter(&self, index: usize) -> Option<char> {
        self.all.get(index).map(|l| l.is)
    }

    fn starts_with(&self, index: usize, text: &str) -> bool {
        (text.chars().enumerate()).all(|(i, c)| self.letter(index + i) == Some(c))
    }

    /// Where `end` stands from `from` on, or the end of the pattern.
    fn find(&self, from: usize, end: char) -> usize {
        (from..self.all.len())
            .find(|i| self.all[*i].is == end)
            .unwrap_or(self.all.len())
    }

    /// Changes the letters `from..to` into `text`.
    fn edit(&mut self, from: usize, to: usize, text: &'static str) {
        if from < to {
            let (start, end) = (self.all[from].start, self.all[to - 1].end);
            self.edits.push((start, end, text));
        }
    }

    /// Turns a letter around, when it stands in the source as itself.
    fn turn(&mut self, index: usize) {
        let letter = self.all[index];
        if letter.end - letter.start > 1 {
            return;
        }
        let other = match letter.is {
            'd' => "D",
            'D' => "d",
            'w' => "W",
            'W' => "w",
            's' => "S",
            'S' => "s",
            'b' => "B",
            'B' => "b",
            'h' => "H",
            'H' => "h",
            'v' => "V",
            'V' => "v",
            'p' => "P",
            'P' => "p",
            '=' => "!",
            '!' => "=",
            _ => return,
        };
        self.edits.push((letter.start, letter.end, other));
    }

    fn pattern(&mut self) {
        let mut around = Vec::new();
        // What stands at the start for the whole pattern, such as `(*UTF8)`.
        while let Some(letter) = self.letter(self.at) {
            let at = self.at;
            self.at += 1;
            match letter {
                '\\' => self.escape(false),
                '[' => self.class(),
                '(' => {
                    if self.starts_with(at, "(?#") || self.starts_with(at, "(*") {
                        self.at = self.find(at, ')') + 1;
                        continue;
                    }
                    around.push(self.branch);
                    self.group();
                    self.branch = Branch {
                        start: self.at,
                        follows: false,
                    };
                }
                ')' => self.branch = around.pop().unwrap_or_default(),
                '|' => {
                    self.branch = Branch {
                        start: self.at,
                        follows: true,
                    };
                }
                '^' | '$' => self.anchor(at),
                '#' if self.is_extended => self.at = self.find(at, '\n') + 1,
                '*' | '+' | '?' => self.quantifier(at),
                '{' => {
                    if let Some(end) = self.counts(at) {
                        self.at = end;
                        self.quantifier(at);
                    }
                }
                _ => {}
            }
        }
    }

    /// The end of a quantifier such as `{1,2}`, when it is one.
    fn counts(&self, open: usize) -> Option<usize> {
        let end = self.find(open, '}');
        let inside: String = self.all.get(open + 1..end)?.iter().map(|l| l.is).collect();
        let (least, most) = inside.split_once(',').unwrap_or((&inside, ""));
        let is_number = |text: &str| text.trim().chars().all(|c| c.is_ascii_digit());
        let any = !least.trim().is_empty() || !most.trim().is_empty();
        (end < self.all.len() && any && is_number(least) && is_number(most)).then_some(end + 1)
    }

    /// Past a quantifier with what stands behind it, if there is one here.
    fn past_quantifier(&self, from: usize) -> usize {
        let end = match self.letter(from) {
            Some('*' | '+' | '?') => from + 1,
            Some('{') => match self.counts(from) {
                Some(end) => end,
                None => return from,
            },
            _ => return from,
        };
        end + usize::from(matches!(self.letter(end), Some('?' | '+')))
    }

    fn quantifier(&mut self, from: usize) {
        self.at = self.past_quantifier(from);
        self.edit(from, self.at, "");
    }

    /// An anchor goes away, with what says how often it comes. One that is an alternative by
    /// itself also goes with its alternative and one bar.
    fn anchor(&mut self, at: usize) {
        self.at = self.past_quantifier(at + 1);
        self.edit(at, self.at, "");
        let next = self.letter(self.at);
        if at != self.branch.start || !matches!(next, None | Some('|' | ')')) {
            return;
        }
        if next == Some('|') {
            self.edit(at, self.at + 1, "");
        } else if self.branch.follows {
            self.edit(at - 1, self.at, "");
        }
    }

    /// Past the opening of a group. A look around turns into its opposite.
    fn group(&mut self) {
        if self.letter(self.at) != Some('?') {
            return;
        }
        self.at += 1;
        for look in ["=", "!", "<=", "<!"] {
            if self.starts_with(self.at, look) {
                self.at += look.len();
                return self.turn(self.at - 1);
            }
        }
        let name = if self.letter(self.at) == Some('P') {
            self.at + 1
        } else {
            self.at
        };
        match self.letter(name) {
            Some('<') => self.at = self.find(name, '>') + 1,
            Some('\'') => self.at = self.find(name + 1, '\'') + 1,
            // The test of `(?(1)a|b)`, which can also be a look around.
            Some('(') => {
                if self.letter(name + 1) != Some('?') {
                    self.at = self.find(name, ')') + 1;
                }
            }
            Some('|' | '>') => self.at = name + 1,
            // Flags, a number or the name of another group.
            _ => {
                while let Some(letter) = self.letter(self.at)
                    && letter != ')'
                {
                    self.at += 1;
                    if letter == ':' {
                        break;
                    }
                }
            }
        }
    }

    /// The letter after a backslash, with all that belongs to it.
    fn escape(&mut self, in_class: bool) {
        let at = self.at;
        let Some(letter) = self.letter(at) else {
            return;
        };
        self.at += 1;
        match letter {
            // In a class this is a backspace.
            'b' | 'B' if in_class => {}
            'd' | 'D' | 'w' | 'W' | 's' | 'S' | 'b' | 'B' | 'h' | 'H' | 'v' | 'V' => {
                self.turn(at);
            }
            'p' | 'P' => {
                self.turn(at);
                self.in_brackets();
            }
            // As it is up to `\E`.
            'Q' => {
                let end = (self.at..self.all.len()).find(|i| self.starts_with(*i, "\\E"));
                self.at = end.map_or(self.all.len(), |end| end + 2);
            }
            'x' | 'o' | 'g' | 'k' => self.in_brackets(),
            'N' if self.counts(self.at).is_none() => self.in_brackets(),
            'c' => self.at += 1,
            _ => {}
        }
    }

    /// Past the name behind an escape.
    fn in_brackets(&mut self) {
        let close = match self.letter(self.at) {
            Some('{') => '}',
            Some('<') => '>',
            Some('\'') => '\'',
            _ => return,
        };
        self.at = self.find(self.at + 1, close) + 1;
    }

    /// Whether PCRE would read a class that starts here as a name, such as `[:alpha:]`.
    fn looks_named(&self, start: usize) -> bool {
        let Some(mark @ (':' | '.' | '=')) = self.letter(start) else {
            return false;
        };
        let mut at = start + 1;
        while let (Some(letter), Some(next)) = (self.letter(at), self.letter(at + 1)) {
            match letter {
                '\\' if matches!(next, ']' | '\\') => at += 1,
                ']' => return false,
                '[' if next == mark => return false,
                _ if letter == mark && next == ']' => return true,
                _ => {}
            }
            at += 1;
        }
        false
    }

    fn class(&mut self) {
        let open = self.at;
        if self.letter(open) == Some('^') {
            self.at += 1;
            // `[^^]` would become `[^]`, and PCRE takes `[:a:]` for a name in the wrong place.
            if self.letter(self.at) != Some('^') && !self.looks_named(self.at) {
                self.edit(open, self.at, "");
            }
        } else if let Some(first) = self.all.get(open) {
            self.edits.push((first.start, first.start, "^"));
        }
        // Right at the start it does not end the class.
        if self.letter(self.at) == Some(']') {
            self.at += 1;
        }
        while let Some(letter) = self.letter(self.at) {
            let at = self.at;
            self.at += 1;
            match letter {
                ']' => return,
                '\\' => self.escape(true),
                '[' => {
                    // `[:alpha:]`
                    let end = self.find(at, ']');
                    let is_named = self.letter(at + 1) == Some(':')
                        && self.letter(end.saturating_sub(1)) == Some(':')
                        && end > at + 2;
                    if is_named {
                        self.at = end + 1;
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The changes of `/pattern/` between single quotes, without those.
    fn check(pattern: &str, expected: &[&str]) {
        let made: Vec<String> = changes(&format!("'/{pattern}/'"))
            .iter()
            .map(|m| m[2..m.len() - 2].to_string())
            .collect();
        assert_eq!(made, expected, "/{pattern}/");
    }

    #[test]
    fn anchors_go_away() {
        check("^a$", &["a$", "^a"]);
        check("a|^b", &["a|b"]);
        check("^", &[""]);
        check(r"\^\$[$a]", &[r"\^\$[^$a]"]);
        check("(^)?a", &["()?a", "(^)a"]);
        check("a$?", &["a"]);
        check("", &[]);
    }

    #[test]
    fn an_anchor_alone_in_its_alternative_goes_with_the_alternative() {
        check("(?:^|,)x", &["(?:|,)x", "(?:,)x"]);
        check("^|,x|$", &["|,x|$", ",x|$", "^|,x", "^|,x|"]);
        check("a|^$|b", &["a|$|b", "a|^|b"]);
        check("(^)", &["()"]);
        check("(?<n>a|$)", &["(?<n>a)", "(?<n>a|)"]);
        check("^|$", &["|$", "$", "^", "^|"]);
        check("((a)|^)", &["((a))", "((a)|)"]);
    }

    #[test]
    fn classes_are_negated_and_back() {
        check("[abc]", &["[^abc]"]);
        check("[^a-c]", &["[a-c]"]);
        check("[]a]+", &["[^]a]+", "[]a]"]);
        check("[^]a+]", &["[]a+]"]);
        check("[^^]", &[]);
        check("[[:alpha:]^$*]", &["[^[:alpha:]^$*]"]);
        check("[a[b]c?", &["[^a[b]c?", "[a[b]c"]);
        check("[a\\]b]", &["[^a\\]b]"]);
    }

    #[test]
    fn escapes_become_their_negation_and_back() {
        for (a, b) in [
            (r"\d", r"\D"),
            (r"\w", r"\W"),
            (r"\s", r"\S"),
            (r"\b", r"\B"),
            (r"\h", r"\H"),
            (r"\v", r"\V"),
            (r"\pL", r"\PL"),
            (r"\p{L}", r"\P{L}"),
        ] {
            check(a, &[b]);
            check(b, &[a]);
        }
        check(r"[\d-]", &[r"[^\d-]", r"[\D-]"]);
        check(r"[\b]", &[r"[^\b]"]);
        check(r"\n\R\K\A\z", &[]);
    }

    #[test]
    fn quantifiers_go_away() {
        check(
            "a+b*?c?d{2}e{1,}f{1,2}+g{,3}",
            &[
                "ab*?c?d{2}e{1,}f{1,2}+g{,3}",
                "a+bc?d{2}e{1,}f{1,2}+g{,3}",
                "a+b*?cd{2}e{1,}f{1,2}+g{,3}",
                "a+b*?c?de{1,}f{1,2}+g{,3}",
                "a+b*?c?d{2}ef{1,2}+g{,3}",
                "a+b*?c?d{2}e{1,}fg{,3}",
                "a+b*?c?d{2}e{1,}f{1,2}+g",
            ],
        );
        check("(?:a+)*", &["(?:a)*", "(?:a+)"]);
        check("a{b}{}{,}", &[]);
        check(r"(a)\1+2", &[r"(a)\1(?:)2"]);
    }

    #[test]
    fn looking_around_becomes_its_opposite() {
        check(
            "(?=a)(?!b)(?<=c)(?<!d)",
            &[
                "(?!a)(?!b)(?<=c)(?<!d)",
                "(?=a)(?=b)(?<=c)(?<!d)",
                "(?=a)(?!b)(?<!c)(?<!d)",
                "(?=a)(?!b)(?<=c)(?<=d)",
            ],
        );
        check("(?(?=a)b|c)", &["(?(?!a)b|c)"]);
    }

    /// What starts with a bracket, a backslash or a comment can hold signs that mean something
    /// else elsewhere.
    #[test]
    fn names_flags_and_comments_stay() {
        for pattern in [
            "(?<a>b)(?P<c>d)(?'e'f)",
            r"\k{a}\k<a>\k'a'\g{1}\g1\x{1F600}\o{17}\N{U+41}\cA\c+",
            "(?i)a(?s-m:b)(?R)(?1)(?+1)(?-1)(?&a)(?P>a)(?P=a)(?>a)(?|a|b)",
            "(?#^a+$)b",
            "(*UTF8)(*ANYCRLF)a",
            r"\Q^a+$\Eb",
            r"\Q^a+$",
            "(a)(?(1)b|c)",
            "}{a}]",
        ] {
            check(pattern, &[]);
        }
        check(r"\N{2}", &[r"\N"]);
    }

    #[test]
    fn each_flag_goes_away() {
        assert_eq!(changes("'/a/iu'"), ["'/a/u'", "'/a/i'"]);
        assert_eq!(changes("' ~^a~x\n'"), ["' ~a~x\n'", "' ~^a~\n'"]);
        // With this one a pattern has comments.
        assert_eq!(changes("'/a # b+\nc+/x'").len(), 2);
        assert_eq!(changes("'/a # b+\nc+/'").len(), 2);
    }

    /// PCRE does not take the pattern without it, so every test would notice that.
    #[test]
    fn a_flag_that_the_pattern_needs_stays() {
        for needs in [
            r"\x{20AC}",
            r"a\x{100}",
            r"\o{777}",
            r"\N{U+41}",
            r"\\x{20ac}",
        ] {
            assert!(changes(&format!("'/{needs}/u'")).is_empty(), "{needs}");
            assert_eq!(changes(&format!("'/{needs}/iu'")).len(), 1, "{needs}");
        }
        for free in [r"\x{41}", r"\x{00FF}", r"\\\x{20AC}", r"\o{101}", "é"] {
            let made = changes(&format!("'/{free}/u'"));
            assert!(made.contains(&format!("'/{free}/'")), "{free}: {made:?}");
        }
    }

    /// `[:x:]` is a name in the wrong place for PCRE.
    #[test]
    fn a_class_does_not_become_a_name() {
        for class in ["[^:x:]", "[^.x.]", "[^=x=]", "[^::]"] {
            check(class, &[]);
        }
        check("[^:x]", &["[:x]"]);
        check("[^:]", &["[:]"]);
        check("[^:x;]", &["[:x;]"]);
    }

    #[test]
    fn any_delimiter_will_do() {
        for (open, close) in [
            ("#", "#"),
            ("~", "~"),
            ("{", "}"),
            ("(", ")"),
            ("<", ">"),
            ("[", "]"),
        ] {
            let made = changes(&format!("'{open}^a{close}'"));
            assert_eq!(made, [format!("'{open}a{close}'")]);
        }
        for text in [
            "''",
            "'a'",
            "'/a'",
            "'/'",
            "'a^a'",
            "'/^a/ b!'",
            "'\\\\a\\\\'",
        ] {
            assert!(changes(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn a_text_keeps_its_quotes_and_escapes() {
        assert_eq!(
            changes(r"'/^\\d+\'/'"),
            [r"'/\\d+\'/'", r"'/^\\D+\'/'", r"'/^\\d\'/'"]
        );
        assert_eq!(
            changes(r#""/^\\d+\$\"\x41\101\u{1F600}/""#),
            [
                r#""/\\d+\$\"\x41\101\u{1F600}/""#,
                r#""/^\\D+\$\"\x41\101\u{1F600}/""#,
                r#""/^\\d\$\"\x41\101\u{1F600}/""#,
                r#""/^\\d+\"\x41\101\u{1F600}/""#,
            ]
        );
        assert_eq!(changes("b'/^a/'"), ["b'/a/'"]);
        // The letter is written as something else, so there is nothing to turn around.
        assert!(changes(r#""/\\\x64/""#).is_empty());
        // `$a` would be a variable.
        assert_eq!(changes("\"/$^a/\""), ["\"/^a/\""]);
        assert_eq!(changes("'/$^a/'"), ["'/^a/'", "'/$a/'"]);
    }
}
