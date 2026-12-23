//! #191: every external host in the code must be named in `PRIVACY_POLICY.md`.
//!
//! The policy is a table of what leaves the machine and to whom. A new
//! provider, download source or update feed in the code without a row in
//! that table makes this test fail, so the check runs on every change and
//! therefore before every release. Add the host to the table (feature, what
//! leaves, to whom, how to turn it off), not to the exemptions below.

use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

/// Source trees that can make network requests.
const SCANNED: &[&str] = &[
    "crates/tingskriver-core/src",
    "crates/tingskriver-app/src",
    "crates/tingskriver-host/src",
    "crates/tingskriver-overlay/src",
    "frontend/src-tauri/src",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("workspace root")
        .to_path_buf()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let name = path.file_name().unwrap().to_string_lossy();
            if name != "tests.rs" && !name.ends_with("_tests.rs") {
                out.push(path);
            }
        }
    }
}

/// Not remote: this machine, private networks, and reserved example names.
fn is_exempt(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host.starts_with("127.")
        || host.starts_with("10.")
        || host.starts_with("192.168.")
        || host.ends_with(".invalid")
        || host.ends_with(".example")
        || host == "example.com"
        || host.ends_with(".example.com")
        || host.ends_with(".eksempel.com")
}

/// `src` with comments, strings and char literals blanked out (same length,
/// line breaks kept), so brackets can be counted in what is left.
fn code_only(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut code = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &src[i..];
        let len = if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            block_comment_len(rest)
        } else if rest.starts_with('"') {
            string_len(&src[..i], rest)
        } else if rest.starts_with('\'') {
            char_literal_len(rest)
        } else {
            0
        };
        if len == 0 {
            i += rest.chars().next().map_or(1, char::len_utf8);
            continue;
        }
        for byte in &mut code[i..i + len] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
        i += len;
    }
    String::from_utf8(code).expect("only whole characters are blanked")
}

/// Rust block comments nest.
fn block_comment_len(rest: &str) -> usize {
    let mut depth = 0;
    let mut i = 0;
    while i < rest.len() {
        match rest.as_bytes().get(i..i + 2) {
            Some(b"/*") => depth += 1,
            Some(b"*/") => depth -= 1,
            _ => {
                i += 1;
                continue;
            }
        }
        i += 2;
        if depth == 0 {
            return i;
        }
    }
    rest.len()
}

/// Length of the string starting at the quote; `before` tells if it is raw.
fn string_len(before: &str, rest: &str) -> usize {
    let prefix = before.trim_end_matches('#');
    if prefix.ends_with('r') {
        let end = format!("\"{}", "#".repeat(before.len() - prefix.len()));
        return rest[1..]
            .find(&end)
            .map_or(rest.len(), |at| 1 + at + end.len());
    }
    let mut chars = rest.char_indices().skip(1);
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '"' => return at + 1,
            _ => {}
        }
    }
    rest.len()
}

/// 0 for a lifetime or loop label.
fn char_literal_len(rest: &str) -> usize {
    let mut chars = rest.char_indices().skip(1);
    let escaped = chars.next().is_some_and(|(_, c)| c == '\\');
    if escaped {
        chars.next();
        return chars.find(|(_, c)| *c == '\'').map_or(0, |(at, _)| at + 1);
    }
    match chars.next() {
        Some((at, '\'')) => at + 1,
        _ => 0,
    }
}

/// Length of the item at the start of `code` (from `code_only`), including
/// further attributes. It ends at its closing `}`, at a `;` or `,` outside
/// brackets, or before the bracket that closes the surrounding block. An
/// unusual item ends too early rather than too late: a false alarm is better
/// than production code that is not scanned.
fn item_len(code: &str) -> usize {
    let mut depth = 0;
    let mut angles = 0;
    let mut previous = ' ';
    for (at, c) in code.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => return at,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 && c == '}' {
                    return at + 1;
                }
            }
            ';' if depth == 0 => return at + 1,
            ',' if depth == 0 && angles == 0 => return at + 1,
            // A generic list follows a name or `::`; a comparison follows a space.
            '<' if depth == 0 && (previous.is_alphanumeric() || matches!(previous, '_' | ':')) => {
                angles += 1
            }
            // Not the arrow in `->` or `=>`.
            '>' if depth == 0 && angles > 0 && !matches!(previous, '-' | '=') => angles -= 1,
            _ => {}
        }
        previous = c;
    }
    code.len()
}

/// `src` without the items marked `#[cfg(test)]`.
fn without_test_items(src: &str) -> String {
    const ATTRIBUTE: &str = "#[cfg(test)]";
    let code = code_only(src);
    let mut kept = String::new();
    let mut from = 0;
    while let Some(at) = code[from..].find(ATTRIBUTE) {
        let start = from + at;
        kept.push_str(&src[from..start]);
        let item = start + ATTRIBUTE.len();
        from = item + item_len(&code[item..]);
    }
    kept.push_str(&src[from..]);
    kept
}

/// Hosts in non-test code. Items marked `#[cfg(test)]` and comment lines are
/// skipped; code after a test item is still scanned.
fn hosts_in(src: &str) -> Vec<String> {
    let url = Regex::new(r"https?://([A-Za-z0-9][A-Za-z0-9.-]*)").unwrap();
    let mut hosts = Vec::new();
    for line in without_test_items(src).lines() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        for caps in url.captures_iter(line) {
            hosts.push(caps[1].trim_end_matches('.').to_string());
        }
    }
    hosts
}

fn undocumented(policy: &str, hosts: &[String]) -> Vec<String> {
    let policy = policy.to_ascii_lowercase();
    let mut missing: Vec<String> = hosts
        .iter()
        .filter(|h| !is_exempt(h) && !policy.contains(&h.to_ascii_lowercase()))
        .cloned()
        .collect();
    missing.sort();
    missing.dedup();
    missing
}

#[test]
fn every_external_host_in_the_code_is_in_the_policy() {
    let root = workspace_root();
    let policy = fs::read_to_string(root.join("PRIVACY_POLICY.md")).expect("PRIVACY_POLICY.md");
    let mut files = Vec::new();
    for dir in SCANNED {
        rust_files(&root.join(dir), &mut files);
    }
    assert!(files.len() > 50, "found only {} source files", files.len());
    let mut missing = Vec::new();
    for file in files {
        let hosts = hosts_in(&fs::read_to_string(&file).unwrap());
        for host in undocumented(&policy, &hosts) {
            missing.push(format!(
                "{}: {host}",
                file.strip_prefix(&root).unwrap().display()
            ));
        }
    }
    assert!(
        missing.is_empty(),
        "hosts missing from PRIVACY_POLICY.md (add a table row):\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_policy_names_no_analytics_and_has_a_real_date() {
    let policy = fs::read_to_string(workspace_root().join("PRIVACY_POLICY.md")).unwrap();
    assert!(!policy.contains("[Current Date]"));
    assert!(!policy.to_ascii_lowercase().contains("posthog"));
    assert!(Regex::new(r"Last updated: \d{1,2} \w+ 20\d\d")
        .unwrap()
        .is_match(&policy));
}

#[test]
fn the_check_can_fail() {
    let src = r#"const A: &str = "https://new-provider.invalid2.net/v1";
// "https://commented.out.net"
const B: &str = "http://localhost:1234";"#;
    let hosts = hosts_in(src);
    assert_eq!(hosts, ["new-provider.invalid2.net", "localhost"]);
    assert_eq!(
        undocumented("| `api.openai.com` |", &hosts),
        ["new-provider.invalid2.net"]
    );
    assert!(undocumented("`new-provider.invalid2.net`", &hosts).is_empty());
}

#[test]
fn code_after_a_test_module_is_still_scanned() {
    let src = "#[cfg(test)]\nmod tests {\n    const T: &str = \"https://only-in-tests.invalid2.net\";\n}\n\nconst P: &str = \"https://after-tests.invalid2.net\";\n";
    assert_eq!(hosts_in(src), ["after-tests.invalid2.net"]);
}

#[test]
fn an_indented_test_module_ends_at_its_own_brace() {
    let src = r#"mod outer {
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) mod tests {
        fn f<'a>(x: &'a str) -> &'a str {
            x
        }
        const L: &str = "https://last-in-tests.invalid2.net";
    }
    const P: &str = "https://after-indented.invalid2.net";
}
"#;
    assert_eq!(hosts_in(src), ["after-indented.invalid2.net"]);
}

/// One module per construct, so that one construct cannot hide that another
/// is read wrongly.
#[test]
fn a_brace_in_a_comment_or_literal_does_not_end_a_test_module() {
    for line in [
        "// }",
        "/* } */",
        "/* } /* } */ } */",
        r#"const S: &str = "}";"#,
        r#"const E: &str = "\" }";"#,
        r##"const R: &str = r#"" } "#;"##,
        "const C: char = '}';",
        r"const Q: [char; 2] = ['\'','}'];",
    ] {
        let src = format!(
            "mod outer {{
    #[cfg(test)]
    mod tests {{
        {line}
        const T: &str = \"https://in-tests.invalid2.net\";
    }}
    const P: &str = \"https://after-tests.invalid2.net\";
}}
"
        );
        assert_eq!(hosts_in(&src), ["after-tests.invalid2.net"], "{line}");
    }
}

#[test]
fn test_only_items_other_than_modules_are_skipped() {
    let src = r#"#[cfg(test)]
fn fixture<A, B>(a: [A; 2], b: B) -> String {
    if true { drop((a, b)); }
    "https://test-fn.invalid2.net".into()
}
const P1: &str = "https://after-fn.invalid2.net";
#[cfg(test)]
fn arrow<F: Fn(u8) -> u8, B>(f: F, b: B) -> &'static str {
    "https://test-arrow.invalid2.net"
}
const P5: &str = "https://after-arrow.invalid2.net";
#[cfg(test)]
use std::{fs, io};
const P2: &str = "https://after-use.invalid2.net";
#[cfg(test)]
const T: [&str; 1] = ["https://test-const.invalid2.net"];
const P3: &str = "https://after-const.invalid2.net";
#[cfg(test)]
mod tests;
const P4: &str = "https://after-mod-file.invalid2.net";
"#;
    assert_eq!(
        hosts_in(src),
        [
            "after-fn.invalid2.net",
            "after-arrow.invalid2.net",
            "after-use.invalid2.net",
            "after-const.invalid2.net",
            "after-mod-file.invalid2.net"
        ]
    );
}

#[test]
fn a_test_only_field_does_not_hide_what_follows_it() {
    let src = r#"fn f() -> S {
    S {
        #[cfg(test)]
        a: "https://test-field.invalid2.net",
        b: "https://next-field.invalid2.net",
        #[cfg(test)]
        small: x < y,
        d: "https://after-comparison.invalid2.net",
        #[cfg(test)]
        c: "https://last-field.invalid2.net"
    }
}
const P: &str = "https://after-struct.invalid2.net";
"#;
    assert_eq!(
        hosts_in(src),
        [
            "next-field.invalid2.net",
            "after-comparison.invalid2.net",
            "after-struct.invalid2.net"
        ]
    );
}

#[test]
fn the_attribute_in_a_comment_or_string_hides_nothing() {
    let src = r##"// #[cfg(test)]
const A: &str = "https://after-comment.invalid2.net";
const B: &str = "#[cfg(test)]";
const C: &str = "https://after-string.invalid2.net";
"##;
    assert_eq!(
        hosts_in(src),
        ["after-comment.invalid2.net", "after-string.invalid2.net"]
    );
}
