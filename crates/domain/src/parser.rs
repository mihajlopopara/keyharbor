//! Workbench command-line parser. Produces raw byte arguments; nothing is ever
//! handed to a shell.
//!
//! Rules (compatible with redis-cli where it matters):
//! - Arguments are separated by spaces/tabs. A newline outside quotes ends a command.
//! - `"..."` supports escapes: `\\ \" \n \r \t \a \b \xHH`.
//! - `'...'` is literal except `\'`.
//! - `""` and `''` produce an empty argument.
//! - A closing quote must be followed by whitespace or end of input.
//! - Lines whose first non-blank character is `#` are comments.

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ParseError {
    #[error("unterminated quote starting at line {line}, column {col}")]
    Unterminated { line: usize, col: usize },
    #[error("closing quote must be followed by a space (line {line}, column {col})")]
    TrailingAfterQuote { line: usize, col: usize },
    #[error("invalid escape sequence at line {line}, column {col}")]
    BadEscape { line: usize, col: usize },
}

pub type Args = Vec<Vec<u8>>;

/// Parse multi-line input into a list of commands (each a list of byte args).
/// Empty lines and comments are skipped.
pub fn parse(input: &str) -> Result<Vec<Args>, ParseError> {
    let src = input.as_bytes();
    let mut cmds = Vec::new();
    let mut cur: Args = Vec::new();
    let mut i = 0;
    let (mut line, mut line_start) = (1usize, 0usize);
    let pos = |i: usize, line: usize, line_start: usize| (line, i - line_start + 1);

    while i < src.len() {
        let b = src[i];
        match b {
            b'\n' => {
                if !cur.is_empty() {
                    cmds.push(std::mem::take(&mut cur));
                }
                i += 1;
                line += 1;
                line_start = i;
            }
            b' ' | b'\t' | b'\r' => i += 1,
            b'#' if cur.is_empty() => {
                while i < src.len() && src[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' | b'\'' => {
                let (l, c) = pos(i, line, line_start);
                let quote = b;
                let mut arg = Vec::new();
                i += 1;
                loop {
                    let Some(&c2) = src.get(i) else {
                        return Err(ParseError::Unterminated { line: l, col: c });
                    };
                    if c2 == quote {
                        i += 1;
                        break;
                    }
                    if c2 == b'\n' {
                        line += 1;
                        line_start = i + 1;
                    }
                    if c2 == b'\\' {
                        let (el, ec) = pos(i, line, line_start);
                        let bad = ParseError::BadEscape { line: el, col: ec };
                        let next = *src.get(i + 1).ok_or(ParseError::Unterminated { line: l, col: c })?;
                        if quote == b'\'' {
                            if next == b'\'' {
                                arg.push(b'\'');
                                i += 2;
                            } else {
                                arg.push(b'\\');
                                i += 1;
                            }
                            continue;
                        }
                        let byte = match next {
                            b'\\' => b'\\',
                            b'"' => b'"',
                            b'n' => b'\n',
                            b'r' => b'\r',
                            b't' => b'\t',
                            b'a' => 0x07,
                            b'b' => 0x08,
                            b'x' => {
                                let h = src.get(i + 2..i + 4).ok_or(bad.clone())?;
                                let s = std::str::from_utf8(h).map_err(|_| bad.clone())?;
                                let v = u8::from_str_radix(s, 16).map_err(|_| bad.clone())?;
                                arg.push(v);
                                i += 4;
                                continue;
                            }
                            // redis-cli keeps unknown escapes literally.
                            other => {
                                arg.push(b'\\');
                                arg.push(other);
                                i += 2;
                                continue;
                            }
                        };
                        arg.push(byte);
                        i += 2;
                        continue;
                    }
                    arg.push(c2);
                    i += 1;
                }
                if let Some(&n) = src.get(i) {
                    if !matches!(n, b' ' | b'\t' | b'\r' | b'\n') {
                        let (l2, c2) = pos(i, line, line_start);
                        return Err(ParseError::TrailingAfterQuote { line: l2, col: c2 });
                    }
                }
                cur.push(arg);
            }
            _ => {
                let start = i;
                while i < src.len() && !matches!(src[i], b' ' | b'\t' | b'\r' | b'\n') {
                    i += 1;
                }
                cur.push(src[start..i].to_vec());
            }
        }
    }
    if !cur.is_empty() {
        cmds.push(cur);
    }
    Ok(cmds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(s: &str) -> Vec<Vec<u8>> {
        let mut v = parse(s).unwrap();
        assert_eq!(v.len(), 1, "expected one command in {s:?}");
        v.remove(0)
    }

    fn strs(args: &[Vec<u8>]) -> Vec<&[u8]> {
        args.iter().map(|a| a.as_slice()).collect()
    }

    #[test]
    fn plain_words() {
        assert_eq!(strs(&one("SET  foo\tbar")), vec![&b"SET"[..], b"foo", b"bar"]);
    }

    #[test]
    fn quotes_and_empty_args() {
        assert_eq!(strs(&one(r#"SET "a b" """#)), vec![&b"SET"[..], b"a b", b""]);
        assert_eq!(strs(&one("SET k ''")), vec![&b"SET"[..], b"k", b""]);
    }

    #[test]
    fn double_quote_escapes_are_bytes() {
        assert_eq!(
            one(r#"SET k "\x00\xff\n\"\\""#)[2],
            vec![0x00, 0xff, b'\n', b'"', b'\\']
        );
    }

    #[test]
    fn single_quotes_are_literal() {
        assert_eq!(one(r"SET k 'a\nb\'c'")[2], b"a\\nb'c".to_vec());
    }

    #[test]
    fn multiline_and_comments() {
        let cmds = parse("# setup\nSET a 1\n\n  GET a  \r\n").unwrap();
        assert_eq!(cmds.len(), 2);
        assert_eq!(strs(&cmds[1]), vec![&b"GET"[..], b"a"]);
    }

    #[test]
    fn newline_inside_quotes_is_kept() {
        let cmds = parse("SET k \"line1\nline2\"\nGET k").unwrap();
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0][2], b"line1\nline2".to_vec());
    }

    #[test]
    fn hash_inside_command_is_argument() {
        assert_eq!(
            strs(&one("SET k #notacomment")),
            vec![&b"SET"[..], b"k", b"#notacomment"]
        );
    }

    #[test]
    fn errors_carry_position() {
        assert_eq!(parse("GET \"abc"), Err(ParseError::Unterminated { line: 1, col: 5 }));
        assert_eq!(
            parse("GET \"a\"b"),
            Err(ParseError::TrailingAfterQuote { line: 1, col: 8 })
        );
        assert_eq!(parse("\nGET \"\\xzz\""), Err(ParseError::BadEscape { line: 2, col: 6 }));
    }

    #[test]
    fn utf8_passthrough() {
        assert_eq!(one("SET clé valeur")[1], "clé".as_bytes().to_vec());
    }
}
