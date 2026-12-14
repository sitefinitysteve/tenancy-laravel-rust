//! Keeps a tenant's SQLite connection to its own file.
//!
//! A SQLite connection can open any other file the process may read: `ATTACH` joins another
//! database, your central one or another tenant's, to the connection, and `VACUUM INTO` writes a
//! copy of the tenant's database wherever it's told. Neither is refused by SQLite, so a tenant's
//! raw SQL, or SQL injection in a tenant's request, could reach every tenant's data. A statement
//! that does either is refused before it runs on a tenant's connection.
//!
//! The statements are read, not searched for words: comments and quoted text are skipped, and only
//! a statement that is an `ATTACH` or `DETACH`, or a `VACUUM` with `INTO`, is refused, so a column
//! named `attach` still works.

/// Why `sql` would reach beyond the tenant's own database file, if it would.
pub(crate) fn refusal(sql: &str) -> Option<&'static str> {
    // SQLite stops reading at a NUL, while this reader would go on, so the two could see different
    // statements. No ordinary statement holds one.
    if sql.contains('\0') {
        return Some("it holds a NUL character");
    }
    let statements = match statements(sql) {
        Ok(statements) => statements,
        // SQLite refuses text it can't read too; this only refuses it first.
        Err(()) => return Some("it couldn't be read"),
    };
    for words in statements {
        let mut words = words.iter().map(String::as_str);
        let mut first = words.next();
        // `EXPLAIN` and `EXPLAIN QUERY PLAN` take a statement after them.
        if first == Some("explain") {
            first = words.next();
            if first == Some("query") {
                words.next();
                first = words.next();
            }
        }
        match first {
            Some("attach") => return Some("`ATTACH` opens another database file"),
            Some("detach") => return Some("`DETACH` is refused along with `ATTACH`"),
            Some("vacuum") if words.any(|word| word == "into") => {
                return Some("`VACUUM INTO` writes a copy of the database to another file");
            }
            _ => {}
        }
    }

    None
}

/// The words of each statement in `sql`, lowercased, with comments, quoted text, and punctuation
/// left out. An error for text SQLite couldn't read either: a string or quoted name left open.
fn statements(sql: &str) -> Result<Vec<Vec<String>>, ()> {
    let mut statements = vec![Vec::new()];
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ';' => statements.push(Vec::new()),
            '-' if chars.peek() == Some(&'-') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                // SQLite lets a comment left open run to the end of the text.
                let mut previous = '\0';
                for c in chars.by_ref() {
                    if previous == '*' && c == '/' {
                        break;
                    }
                    previous = c;
                }
            }
            '\'' | '"' | '`' | '[' => {
                let close = if c == '[' { ']' } else { c };
                let mut closed = false;
                while let Some(c) = chars.next() {
                    if c == close {
                        // A doubled quote stands for one inside the text.
                        if close != ']' && chars.peek() == Some(&close) {
                            chars.next();
                            continue;
                        }
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return Err(());
                }
                // Quoted text is a value or a name, never a keyword. A marker keeps it from
                // joining the words on either side.
                if let Some(words) = statements.last_mut() {
                    words.push(String::new());
                }
            }
            // A parameter, read as SQLite reads one: a name after `$`, `@`, `:` or `#`, with any
            // `::` in it, and, for a name, a suffix in parentheses that runs to the first `)` or
            // space, quotes and all. Read as anything else, the quotes in a suffix such as
            // `$a(')` would hide what follows from this reader, but not from SQLite.
            '$' | '@' | ':' | '#' => {
                let mut named = false;
                while let Some(&next) = chars.peek() {
                    if next.is_alphanumeric() || next == '_' || next == '$' || !next.is_ascii() {
                        named = true;
                        chars.next();
                    } else if next == '(' && named {
                        chars.next();
                        let mut closed = false;
                        for c in chars.by_ref() {
                            if c == ')' {
                                closed = true;
                                break;
                            }
                            if c.is_whitespace() {
                                break;
                            }
                        }
                        if !closed {
                            return Err(());
                        }
                        break;
                    } else if next == ':' {
                        chars.next();
                        if chars.peek() != Some(&':') {
                            break;
                        }
                        chars.next();
                    } else {
                        break;
                    }
                }
                // A value, never a keyword.
                if let Some(words) = statements.last_mut() {
                    words.push(String::new());
                }
            }
            c if c.is_alphanumeric() || c == '_' => {
                let mut word = c.to_lowercase().collect::<String>();
                while let Some(&next) = chars.peek() {
                    if next.is_alphanumeric() || next == '_' || next == '$' {
                        word.extend(next.to_lowercase());
                        chars.next();
                    } else {
                        break;
                    }
                }
                if let Some(words) = statements.last_mut() {
                    words.push(word);
                }
            }
            _ => {}
        }
    }

    Ok(statements)
}

#[cfg(test)]
mod tests {
    use super::refusal;

    #[test]
    fn statements_that_open_another_file_are_refused() {
        for sql in [
            "ATTACH DATABASE 'central.sqlite' AS central",
            "attach 'central.sqlite' as central",
            "  /* hello */ Attach 'x' AS y",
            "-- a comment\nATTACH 'x' AS y",
            "SELECT 1; ATTACH 'x' AS y",
            "SELECT 'a;b'; attach 'x' as y",
            "EXPLAIN ATTACH 'x' AS y",
            "EXPLAIN QUERY PLAN ATTACH 'x' AS y",
            "DETACH y",
            "VACUUM INTO '/tmp/copy.sqlite'",
            "vacuum main into '/tmp/copy.sqlite'",
            "SELECT 'unfinished",
            "SELECT \"unfinished",
            "SELECT [unfinished",
            "SELECT `unfinished",
            // SQLite's comments don't nest: the first `*/` ends this one.
            "/* /* */ ATTACH 'x' AS y",
            "SELECT 1 /* */; ATTACH 'x' AS y */",
            // `[` names end at the first `]`, with no doubling.
            "SELECT [a]]; ATTACH 'x' AS y",
            // A backslash is an ordinary character in SQLite strings.
            "SELECT 'a\\'; ATTACH 'x' AS y",
            "VACUUM \"main\" INTO 'copy.sqlite'",
            "VACUUM [main] INTO 'copy.sqlite'",
            "VACUUM\nINTO 'copy.sqlite'",
            "SELECT 1;\tATTACH 'x' AS y",
            "explain query plan vacuum into 'copy.sqlite'",
            "SELECT 1\0; ATTACH 'x' AS y",
            "SELECT 1 -- \0",
            // A parameter's suffix in parentheses runs to the first `)`, quotes and all.
            "SELECT $a(');ATTACH'x'AS'y'--')",
            "SELECT @a(');ATTACH'x'AS'y'--')",
            "SELECT :a(');ATTACH'x'AS'y'--')",
            "SELECT $a::b(');ATTACH'x'AS'y'--')",
            // One with no `)` before a space is refused, as SQLite refuses it.
            "SELECT $a(' b')",
        ] {
            assert!(refusal(sql).is_some(), "{sql}");
        }
    }

    #[test]
    fn ordinary_statements_that_mention_the_words_run() {
        for sql in [
            "SELECT attach, detach FROM notes",
            "CREATE TABLE notes (attach text, \"into\" text)",
            "INSERT INTO notes (attach) VALUES ('ATTACH DATABASE x AS y')",
            "SELECT * FROM \"attach\"",
            "VACUUM",
            "UPDATE files SET path = 'vacuum into'",
            "SELECT 1 -- ATTACH 'x' AS y",
            "SELECT 1 /* ; ATTACH 'x' AS y */",
            "SELECT 'it''s'; SELECT [attach] FROM t",
            "SELECT \"a\"\"b\" FROM t; SELECT `a``attach` FROM t",
            "VACUUM \"into\"",
            "VACUUM main",
            "SELECT 1 /* unclosed ATTACH 'x' AS y",
            "SELECT $attach, :attach, @attach",
            "SELECT $a(1), $a::b, :x::y FROM t",
            "SELECT a$b, x::text FROM t",
            "CREATE TRIGGER t AFTER INSERT ON a BEGIN SELECT 1; END",
        ] {
            assert_eq!(refusal(sql), None, "{sql}");
        }
    }
}
