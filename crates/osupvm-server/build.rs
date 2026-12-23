use flate2::write::GzEncoder;
use flate2::Compression;
use std::env;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

fn minify_html(src: &str) -> String {
    // Strip HTML comments (<!-- ... -->)
    let mut no_comments = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(start) = rest.find("<!--") {
        no_comments.push_str(&rest[..start]);
        if let Some(end) = rest[start + 4..].find("-->") {
            rest = &rest[start + 4 + end + 3..];
        } else {
            rest = "";
            break;
        }
    }
    no_comments.push_str(rest);

    // Trim lines and collapse inter-tag whitespace
    let mut out = String::with_capacity(no_comments.len());
    let mut prev_ended_gt = false;
    for line in no_comments.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() && !prev_ended_gt && !trimmed.starts_with('<') {
            out.push(' ');
        }
        out.push_str(trimmed);
        prev_ended_gt = trimmed.ends_with('>');
    }
    out
}

fn minify_css(src: &str) -> String {
    // Strip /* ... */ comments while respecting quoted strings
    let bytes = src.as_bytes();
    let mut stripped = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            stripped.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                stripped.push(bytes[i] as char);
            } else if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            stripped.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            stripped.push(' ');
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        stripped.push(ch);
        i += ch.len_utf8();
    }

    // Collapse whitespace and trim around structural punctuation
    let mut out = String::with_capacity(stripped.len());
    let mut in_q: Option<char> = None;
    let mut escaped = false;
    let mut pending_space = false;
    for ch in stripped.chars() {
        if let Some(q) = in_q {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_q = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            in_q = Some(ch);
            out.push(ch);
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() && !matches!(out.chars().last(), Some('{' | '}' | ';' | ':' | ',')) {
                pending_space = true;
            }
            continue;
        }
        if matches!(ch, '{' | '}' | ';' | ',' | ':') {
            pending_space = false;
            if ch == '}' && out.ends_with(';') {
                out.pop();
            }
            out.push(ch);
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

fn can_precede_regex(prev_sig: Option<char>, prev_word: &str) -> bool {
    if matches!(prev_word, "return" | "throw" | "case" | "in" | "of" | "typeof" | "void" | "delete" | "new" | "await" | "yield" | "else") {
        return true;
    }
    matches!(
        prev_sig,
        None | Some('(' | '[' | '{' | ',' | ';' | '=' | ':' | '!' | '&' | '|' | '?' | '+' | '-' | '*' | '%' | '^' | '~' | '<' | '>')
    )
}

fn minify_js(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let len = chars.len();
    let mut i = 0;

    // 1. Strip block/line comments while preserving strings, template literals, and regex literals
    let mut cleaned = String::with_capacity(src.len());
    let mut prev_sig: Option<char> = None;
    let mut prev_word = String::new();

    // Stack for nested template literal `${ ... }` expressions
    let mut tpl_brace_stack: Vec<usize> = Vec::new();
    let mut in_template = false;

    while i < len {
        let ch = chars[i];

        if in_template {
            cleaned.push(ch);
            if ch == '\\' && i + 1 < len {
                i += 1;
                cleaned.push(chars[i]);
            } else if ch == '`' {
                in_template = false;
                prev_sig = Some('`');
                prev_word.clear();
            } else if ch == '$' && i + 1 < len && chars[i + 1] == '{' {
                i += 1;
                cleaned.push('{');
                in_template = false;
                tpl_brace_stack.push(1);
                prev_sig = Some('{');
                prev_word.clear();
            }
            i += 1;
            continue;
        }

        // Handle braces inside template `${...}` expressions
        if let Some(depth) = tpl_brace_stack.last_mut() {
            if ch == '{' {
                *depth += 1;
            } else if ch == '}' {
                *depth -= 1;
                if *depth == 0 {
                    tpl_brace_stack.pop();
                    cleaned.push('}');
                    in_template = true;
                    i += 1;
                    continue;
                }
            }
        }

        if ch == '"' || ch == '\'' {
            let q = ch;
            cleaned.push(q);
            i += 1;
            while i < len {
                let c = chars[i];
                cleaned.push(c);
                if c == '\\' && i + 1 < len {
                    i += 1;
                    cleaned.push(chars[i]);
                } else if c == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            prev_sig = Some(q);
            prev_word.clear();
            continue;
        }

        if ch == '`' {
            cleaned.push('`');
            in_template = true;
            i += 1;
            continue;
        }

        if ch == '/' && i + 1 < len {
            let next = chars[i + 1];
            if next == '/' {
                i += 2;
                while i < len && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            if next == '*' {
                i += 2;
                while i + 1 < len && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i = (i + 2).min(len);
                cleaned.push(' ');
                continue;
            }
            if can_precede_regex(prev_sig, &prev_word) {
                cleaned.push('/');
                i += 1;
                let mut in_class = false;
                while i < len {
                    let c = chars[i];
                    cleaned.push(c);
                    if c == '\\' && i + 1 < len {
                        i += 1;
                        cleaned.push(chars[i]);
                    } else if c == '[' {
                        in_class = true;
                    } else if c == ']' {
                        in_class = false;
                    } else if c == '/' && !in_class {
                        i += 1;
                        break;
                    } else if c == '\n' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                prev_sig = Some('/');
                prev_word.clear();
                continue;
            }
        }

        cleaned.push(ch);
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' {
            if prev_sig.map(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$').unwrap_or(false) {
                prev_word.push(ch);
            } else {
                prev_word.clear();
                prev_word.push(ch);
            }
            prev_sig = Some(ch);
        } else if !ch.is_whitespace() {
            prev_sig = Some(ch);
            prev_word.clear();
        }
        i += 1;
    }

    // 2. Collapse leading/trailing indentation and blank lines while preserving template literals
    let mut out = String::with_capacity(cleaned.len());
    let mut in_tpl = false;
    let mut depth_stack: Vec<usize> = Vec::new();
    let cc: Vec<char> = cleaned.chars().collect();
    let mut j = 0;
    while j < cc.len() {
        let mut line = String::new();
        while j < cc.len() && cc[j] != '\n' {
            line.push(cc[j]);
            j += 1;
        }
        let had_nl = j < cc.len() && cc[j] == '\n';
        if had_nl {
            j += 1;
        }

        if in_tpl {
            out.push_str(&line);
            if had_nl {
                out.push('\n');
            }
        } else {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(trimmed);
        }

        // Update template state by scanning line
        let lc: Vec<char> = line.chars().collect();
        let mut k = 0;
        while k < lc.len() {
            let c = lc[k];
            if in_tpl {
                if c == '\\' {
                    k += 2;
                    continue;
                } else if c == '`' {
                    in_tpl = false;
                } else if c == '$' && k + 1 < lc.len() && lc[k + 1] == '{' {
                    in_tpl = false;
                    depth_stack.push(1);
                    k += 2;
                    continue;
                }
            } else if c == '"' || c == '\'' {
                let q = c;
                k += 1;
                while k < lc.len() {
                    if lc[k] == '\\' {
                        k += 2;
                    } else if lc[k] == q {
                        break;
                    } else {
                        k += 1;
                    }
                }
            } else if c == '`' {
                in_tpl = true;
            } else if let Some(d) = depth_stack.last_mut() {
                if c == '{' {
                    *d += 1;
                } else if c == '}' {
                    *d -= 1;
                    if *d == 0 {
                        depth_stack.pop();
                        in_tpl = true;
                    }
                }
            }
            k += 1;
        }
    }
    out
}

fn gzip_best(bytes: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::best());
    enc.write_all(bytes).expect("gzip write");
    enc.finish().expect("gzip finish")
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let web_dir = manifest_dir.join("../../web");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let assets: [(&str, &str, &str); 5] = [
        ("index.html", "index_html", "html"),
        ("css/style.css", "style_css", "css"),
        ("js/api.js", "api_js", "js"),
        ("js/app.js", "app_js", "js"),
        ("js/charts.js", "charts_js", "js"),
    ];

    let mut manifest_rs = String::new();
    for (rel, sym, kind) in assets {
        let path = web_dir.join(rel);
        println!("cargo:rerun-if-changed={}", path.display());
        let raw = fs::read_to_string(&path).expect("read web asset");
        let raw_len = raw.len();
        let minified = match kind {
            "html" => minify_html(&raw),
            "css" => minify_css(&raw),
            "js" => minify_js(&raw),
            _ => raw,
        };
        let gz = gzip_best(minified.as_bytes());
        let out_gz = out_dir.join(format!("{sym}.gz"));
        fs::write(&out_gz, &gz).expect("write gz asset");
        manifest_rs.push_str(&format!(
            "pub const {upper}_GZ: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{sym}.gz\"));\n",
            upper = sym.to_ascii_uppercase(),
        ));
        let _ = (raw_len, minified.len());
    }

    fs::write(out_dir.join("web_assets.rs"), manifest_rs).expect("write web_assets.rs");
}
