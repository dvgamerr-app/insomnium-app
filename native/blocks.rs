#[derive(Clone, Copy)]
enum Kind {
    For,
    If,
}

struct Frame {
    kind: Kind,
    otherwise: bool,
}

pub fn split(input: &str) -> Result<(&str, &str, &str), String> {
    let mut frames = vec![Frame {
        kind: Kind::For,
        otherwise: false,
    }];
    let mut remaining = input;
    let mut alternative = None;
    let mut tags = 0usize;
    while let Some((start, _)) = remaining
        .match_indices('{')
        .find(|(index, _)| matches!(remaining.as_bytes().get(index + 1), Some(b'{' | b'%')))
    {
        tags += 1;
        if tags > 4096 {
            return Err("Template block exceeds 4096 tags".into());
        }
        let offset = input.len() - remaining.len() + start;
        let legacy = remaining.as_bytes()[start + 1] == b'%';
        let expression = &remaining[start + 2..];
        let (tag, rest) = if legacy {
            super::split_legacy(expression)?
        } else {
            super::split_template(expression)?
        };
        if !legacy {
            remaining = rest;
            continue;
        }
        let tag = tag.trim();
        let (name, arguments) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
        let arguments = arguments.trim();
        match name {
            "for" | "if" => {
                if arguments.is_empty() {
                    return Err("Template block requires an expression".into());
                }
                if frames.len() >= 16 {
                    return Err("Template block exceeds 16 nested blocks".into());
                }
                frames.push(Frame {
                    kind: if name == "for" { Kind::For } else { Kind::If },
                    otherwise: false,
                });
            }
            "else" => {
                let frame = frames.last_mut().ok_or("Unexpected template else")?;
                if !arguments.is_empty() || frame.otherwise {
                    return Err("Unexpected template else".into());
                }
                frame.otherwise = true;
                if frames.len() == 1 {
                    alternative = Some((offset, input.len() - rest.len()));
                }
            }
            "elif" | "elseif" => {
                if arguments.is_empty()
                    || !frames
                        .last()
                        .is_some_and(|frame| matches!(frame.kind, Kind::If) && !frame.otherwise)
                {
                    return Err("Unexpected template elif".into());
                }
            }
            "endfor" | "endif" => {
                if !arguments.is_empty()
                    || !frames.last().is_some_and(|frame| {
                        matches!(
                            (frame.kind, name),
                            (Kind::For, "endfor") | (Kind::If, "endif")
                        )
                    })
                {
                    return Err("Mismatched template block ending".into());
                }
                frames.pop();
                if frames.is_empty() {
                    return Ok(match alternative {
                        Some((end, start)) => (&input[..end], &input[start..offset], rest),
                        None => (&input[..offset], "", rest),
                    });
                }
            }
            _ => {}
        }
        remaining = rest;
    }
    Err("Missing endfor in template".into())
}

pub fn variable(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        || matches!(
            name,
            "_" | "loop"
                | "true"
                | "false"
                | "none"
                | "null"
                | "undefined"
                | "and"
                | "or"
                | "not"
                | "in"
                | "is"
                | "if"
                | "else"
                | "elif"
                | "elseif"
                | "endif"
                | "for"
                | "endfor"
                | "set"
                | "endset"
                | "as"
                | "block"
                | "endblock"
                | "macro"
                | "endmacro"
                | "call"
                | "endcall"
                | "import"
                | "from"
                | "extends"
                | "include"
                | "raw"
                | "endraw"
                | "filter"
                | "endfilter"
                | "autoescape"
                | "endautoescape"
                | "do"
                | "with"
                | "endwith"
                | "break"
                | "continue"
                | "recursive"
        )
    {
        return Err("Use an ASCII template variable up to 128 bytes that is not reserved".into());
    }
    Ok(())
}

pub fn binding<'a>(command: &str, arguments: &'a str) -> Result<(&'a str, &'a str), String> {
    let (name, source) = match command {
        "for" => {
            let (name, tail) = arguments
                .trim()
                .split_once(char::is_whitespace)
                .ok_or("Expected for name in array")?;
            let rhs = tail
                .trim_start()
                .strip_prefix("in")
                .and_then(|s| s.strip_prefix(char::is_whitespace))
                .ok_or("Expected for name in array")?;
            (name, rhs)
        }
        "set" => arguments
            .split_once('=')
            .ok_or("Expected set name = value")?,
        _ => return Err("Expected set or for".into()),
    };
    variable(name.trim())?;
    if source.trim().is_empty() {
        return Err("Expected a template value".into());
    }
    Ok((name.trim(), source.trim()))
}
