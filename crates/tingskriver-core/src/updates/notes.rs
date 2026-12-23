//! Release notes (`docs/changelog/<version>.md`) as blocks the update dialog
//! draws as plain text. Only what the changelogs use: headings, bullets and
//! paragraphs. Links keep their text and lose their address.

/// Notes come from the network; the dialog never lays out more than this.
const MAX_BLOCKS: usize = 200;
const MAX_CHARS: usize = 2_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading(String),
    Bullet(String),
    Text(String),
}

/// The blocks of `markdown`, without the title line ("# Tingskriver 0.5.6"),
/// which the dialog already shows.
pub fn blocks(markdown: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    // Whether the last block goes on when the next line is plain text.
    let mut open = false;
    for line in markdown.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("<!--") {
            open = false;
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            open = false;
            let level = 1 + rest.chars().take_while(|c| *c == '#').count();
            let text = plain(rest.trim_start_matches('#'));
            if level > 1 && !text.is_empty() {
                blocks.push(Block::Heading(text));
            }
        } else if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            blocks.push(Block::Bullet(plain(rest)));
            open = true;
        } else {
            let text = plain(line);
            match blocks.last_mut() {
                Some(Block::Bullet(last) | Block::Text(last)) if open => {
                    last.push(' ');
                    last.push_str(&text);
                }
                _ => blocks.push(Block::Text(text)),
            }
            open = true;
        }
    }
    blocks.truncate(MAX_BLOCKS);
    for Block::Heading(text) | Block::Bullet(text) | Block::Text(text) in &mut blocks {
        if let Some((at, _)) = text.char_indices().nth(MAX_CHARS) {
            text.truncate(at);
            text.push('…');
        }
    }
    blocks
}

/// The text without link addresses, emphasis and code marks.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text.trim();
    while let Some(start) = rest.find('[') {
        let link = rest[start..].find("](").and_then(|middle| {
            let address = start + middle + 2;
            let end = rest[address..].find(')')?;
            Some((&rest[start + 1..start + middle], address + end + 1))
        });
        let Some((label, end)) = link else {
            break;
        };
        out.push_str(&rest[..start]);
        out.push_str(label);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out.replace("**", "").replace('`', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changelog_becomes_headings_and_bullets_without_addresses() {
        let notes = "# Tingskriver 0.5.6\n\nUdgivet 2026-12-01. Første\nlinje.\n\n## Tilføjet\n\n\
                     - Import **af** lyd ([#306](https://example.com/pull/306))\n  på to linjer\n\
                     - Kør `Setup.exe` [igen\n";
        assert_eq!(
            blocks(notes),
            [
                Block::Text("Udgivet 2026-12-01. Første linje.".into()),
                Block::Heading("Tilføjet".into()),
                Block::Bullet("Import af lyd (#306) på to linjer".into()),
                Block::Bullet("Kør Setup.exe [igen".into()),
            ]
        );
    }

    #[test]
    fn empty_notes_have_no_blocks() {
        assert!(blocks("").is_empty());
        assert!(blocks("# Tingskriver 0.5.6\n\n<!-- intern -->\n").is_empty());
    }

    #[test]
    fn huge_notes_are_cut() {
        assert_eq!(blocks(&"- æ\n".repeat(5_000)).len(), MAX_BLOCKS);
        let [Block::Text(text)] = &blocks(&"å".repeat(9_000))[..] else {
            panic!("one block");
        };
        assert_eq!(text.chars().count(), MAX_CHARS + 1);
    }
}
