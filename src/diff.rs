use crate::model::*;
use anyhow::{Result, bail, ensure};
use std::path::Path;

/// Parse a unified git diff into one entry per text file.
///
/// Binary and deleted files are skipped. Every surviving entry stores the raw
/// file section (including context lines) in `patch`, plus the added lines with
/// their line numbers on the new side.
pub fn parse(input: &str) -> Result<Vec<FileDiff>> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let lines: Vec<&str> = input.lines().collect();
    let mut starts = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.starts_with("diff --git") {
            ensure!(
                line.starts_with("diff --git "),
                "Ungültiger Diff-Kopf in Zeile {}",
                index + 1
            );
            starts.push(index);
        }
    }

    if starts.is_empty() {
        ensure!(
            lines.iter().all(|line| line.trim().is_empty()),
            "Kein Git-Diff gefunden"
        );
        return Ok(Vec::new());
    }

    let mut files = Vec::new();
    for (number, &start) in starts.iter().enumerate() {
        let end = starts.get(number + 1).copied().unwrap_or(lines.len());
        let mut section = &lines[start..end];
        while section.last().is_some_and(|line| line.is_empty()) {
            section = &section[..section.len() - 1];
        }
        if let Some(file) = parse_section(section)? {
            files.push(file);
        }
    }
    Ok(files)
}

fn parse_section(section: &[&str]) -> Result<Option<FileDiff>> {
    let header = section[0]
        .strip_prefix("diff --git ")
        .expect("section starts with a git header");
    let (_, header_new) = parse_git_header(header)?;

    let mut plus_target: Option<String> = None;
    let mut rename_target: Option<String> = None;
    let mut saw_minus = false;
    let mut saw_plus = false;
    let mut saw_hunks = false;
    let mut deleted = false;
    let mut binary = false;
    let mut explains_no_hunks = false;
    let mut added = Vec::new();
    let mut index = 1;

    while index < section.len() {
        if binary {
            break;
        }
        let line = section[index];

        if line == "GIT binary patch"
            || (line.starts_with("Binary files ") && line.ends_with(" differ"))
        {
            binary = true;
            index += 1;
            continue;
        }
        if line.starts_with("Binary files ") {
            bail!("Ungültige Binärdatei-Zeile: {line}");
        }

        if !saw_minus && !saw_hunks {
            if let Some(rest) = line.strip_prefix("--- ") {
                let old_null = parse_file_path(rest, "a/")?.is_none();
                saw_minus = true;
                explains_no_hunks |= old_null;
                index += 1;
                continue;
            }
            if line.starts_with("+++ ") {
                bail!("+++-Zeile ohne vorherige ---Zeile");
            }
            if line.starts_with("@@") {
                bail!("Hunk ohne Dateiköpfe");
            }
            if let Some(rest) = line.strip_prefix("deleted file mode ") {
                validate_mode(rest)?;
                deleted = true;
                explains_no_hunks = true;
            } else if let Some(rest) = line.strip_prefix("new file mode ") {
                validate_mode(rest)?;
                explains_no_hunks = true;
            } else if let Some(rest) = line.strip_prefix("old mode ") {
                validate_mode(rest)?;
                explains_no_hunks = true;
            } else if let Some(rest) = line.strip_prefix("new mode ") {
                validate_mode(rest)?;
                explains_no_hunks = true;
            } else if let Some(rest) = line.strip_prefix("rename from ") {
                parse_metadata_path(rest)?;
            } else if let Some(rest) = line.strip_prefix("rename to ") {
                rename_target = Some(parse_metadata_path(rest)?);
                explains_no_hunks = true;
            } else if let Some(rest) = line.strip_prefix("copy from ") {
                parse_metadata_path(rest)?;
            } else if let Some(rest) = line.strip_prefix("copy to ") {
                rename_target = Some(parse_metadata_path(rest)?);
                explains_no_hunks = true;
            } else if let Some(rest) = line.strip_prefix("similarity index ") {
                validate_percent(rest)?;
            } else if let Some(rest) = line.strip_prefix("dissimilarity index ") {
                validate_percent(rest)?;
            } else if let Some(rest) = line.strip_prefix("index ") {
                validate_index(rest)?;
            } else {
                bail!("Unerwartete Zeile im Diff-Kopf: {line}");
            }
            index += 1;
            continue;
        }

        if saw_minus && !saw_plus {
            let Some(rest) = line.strip_prefix("+++ ") else {
                bail!("+++-Zeile fehlt");
            };
            plus_target = parse_file_path(rest, "b/")?;
            if plus_target.is_none() {
                deleted = true;
            }
            saw_plus = true;
            index += 1;
            continue;
        }

        if line.starts_with("@@") {
            ensure!(saw_plus, "Hunk ohne Dateiköpfe");
            saw_hunks = true;
            parse_hunk(section, &mut index, &mut added)?;
            continue;
        }

        bail!("Unerwartete Zeile: {line}");
    }

    ensure!(saw_minus == saw_plus, "+++-Zeile fehlt");
    ensure!(
        saw_hunks || explains_no_hunks || binary,
        "Diff-Abschnitt enthält keine Änderungen"
    );

    if binary || deleted {
        return Ok(None);
    }

    let target = plus_target.or(rename_target).unwrap_or(header_new);
    ensure!(!target.is_empty(), "Leerer Dateipfad");

    let mut patch = String::new();
    for line in section {
        patch.push_str(line);
        patch.push('\n');
    }

    Ok(Some(FileDiff {
        language: detect_language(&target),
        path: target,
        added,
        patch,
    }))
}

pub(crate) fn is_supported(path: &str) -> bool {
    detect_language(path) != Language::Unknown
}

/// True when both paths map to the same supported language.
pub(crate) fn same_language(old: &str, new: &str) -> bool {
    let language = detect_language(new);
    language != Language::Unknown && detect_language(old) == language
}

fn detect_language(path: &str) -> Language {
    let extension = Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("ts" | "tsx" | "mts" | "cts") => Language::TypeScript,
        Some("js" | "jsx" | "mjs" | "cjs") => Language::JavaScript,
        Some("php") => Language::Php,
        Some("rs") => Language::Rust,
        _ => Language::Unknown,
    }
}

#[derive(Debug, Clone, Copy)]
struct HunkHeader {
    old_count: u32,
    new_start: u32,
    new_count: u32,
}

fn parse_hunk(section: &[&str], index: &mut usize, added: &mut Vec<AddedLine>) -> Result<()> {
    let header = parse_hunk_header(section[*index])?;
    *index += 1;

    let mut old_left = header.old_count;
    let mut new_left = header.new_count;
    let mut new_line = u64::from(header.new_start);
    let mut previous_was_content = false;

    while old_left > 0 || new_left > 0 {
        ensure!(*index < section.len(), "Hunk ist unvollständig");
        let line = section[*index];
        *index += 1;

        let Some(&prefix) = line.as_bytes().first() else {
            bail!("Leere Zeile im Hunk");
        };
        match prefix {
            b' ' => {
                ensure!(
                    old_left > 0 && new_left > 0,
                    "Kontextzeile überschreitet den Hunk-Bereich"
                );
                old_left -= 1;
                new_left -= 1;
                ensure!(new_line <= u64::from(u32::MAX), "Zeilennummer läuft über");
                new_line += 1;
                previous_was_content = true;
            }
            b'+' => {
                ensure!(new_left > 0, "Hinzugefügte Zeile überschreitet den Hunk");
                new_left -= 1;
                ensure!(new_line <= u64::from(u32::MAX), "Zeilennummer läuft über");
                added.push(AddedLine {
                    number: new_line as u32,
                    text: line[1..].to_string(),
                });
                new_line += 1;
                previous_was_content = true;
            }
            b'-' => {
                ensure!(old_left > 0, "Entfernte Zeile überschreitet den Hunk");
                old_left -= 1;
                previous_was_content = true;
            }
            b'\\' => {
                ensure!(
                    is_no_newline_marker(line),
                    "Ungültige Zeile im Hunk: {line:?}"
                );
                ensure!(previous_was_content, "Unerwartete No-Newline-Markierung");
                previous_was_content = false;
            }
            _ => bail!("Ungültige Zeile im Hunk: {line:?}"),
        }
    }

    while *index < section.len() && section[*index].starts_with('\\') {
        let marker = section[*index];
        ensure!(
            is_no_newline_marker(marker),
            "Ungültige Zeile im Hunk: {marker:?}"
        );
        ensure!(previous_was_content, "Unerwartete No-Newline-Markierung");
        previous_was_content = false;
        *index += 1;
    }

    Ok(())
}

fn is_no_newline_marker(line: &str) -> bool {
    line.starts_with("\\ ")
}

fn parse_hunk_header(line: &str) -> Result<HunkHeader> {
    let rest = line
        .strip_prefix("@@ -")
        .ok_or_else(|| anyhow::anyhow!("Ungültiger Hunk-Kopf: {line}"))?;
    let (old, rest) = rest
        .split_once(" +")
        .ok_or_else(|| anyhow::anyhow!("Ungültiger Hunk-Kopf: {line}"))?;
    let (new, tail) = rest
        .split_once(" @@")
        .ok_or_else(|| anyhow::anyhow!("Ungültiger Hunk-Kopf: {line}"))?;
    ensure!(
        tail.is_empty() || tail.starts_with(' ') || tail.starts_with('\t'),
        "Ungültiger Hunk-Kopf: {line}"
    );

    let (old_start, old_count) = parse_range(old)?;
    let (new_start, new_count) = parse_range(new)?;
    ensure!(
        old_count > 0 || new_count > 0,
        "Leerer Hunk-Bereich: {line}"
    );
    validate_range(old_start, old_count)?;
    validate_range(new_start, new_count)?;

    Ok(HunkHeader {
        old_count,
        new_start,
        new_count,
    })
}

fn parse_range(range: &str) -> Result<(u32, u32)> {
    match range.split_once(',') {
        Some((start, count)) => Ok((parse_number(start)?, parse_number(count)?)),
        None => Ok((parse_number(range)?, 1)),
    }
}

fn validate_range(start: u32, count: u32) -> Result<()> {
    if count > 0 {
        ensure!(start > 0, "Zeilennummer 0 in nichtleerem Hunk-Bereich");
        ensure!(
            start.checked_add(count - 1).is_some(),
            "Hunk-Bereich läuft über"
        );
    }
    Ok(())
}

fn parse_number(value: &str) -> Result<u32> {
    ensure!(
        !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()),
        "Ungültige Zahl im Hunk-Kopf"
    );
    value
        .parse::<u32>()
        .map_err(|_| anyhow::anyhow!("Zahl im Hunk-Kopf ist zu groß"))
}

fn parse_git_header(rest: &str) -> Result<(String, String)> {
    ensure!(!rest.trim().is_empty(), "Diff-Kopf ohne Pfade");

    let (old, new) = if rest.starts_with('"') {
        let (old, remainder) = unquote_prefix(rest)?;
        let remainder = remainder
            .strip_prefix(' ')
            .ok_or_else(|| anyhow::anyhow!("Pfad im Diff-Kopf fehlt"))?;
        let (new, tail) = if remainder.starts_with('"') {
            unquote_prefix(remainder)?
        } else {
            (remainder.to_string(), "")
        };
        ensure!(
            tail.is_empty() || tail.starts_with('\t'),
            "Unerwarteter Rest im Diff-Kopf"
        );
        (old, new)
    } else {
        let mut best: Option<(usize, String, String)> = None;
        for (split, _) in rest.match_indices(' ') {
            let old = &rest[..split];
            let new_token = &rest[split + 1..];
            if old.is_empty() || new_token.is_empty() {
                continue;
            }
            let new = if new_token.starts_with('"') {
                let Ok((path, tail)) = unquote_prefix(new_token) else {
                    continue;
                };
                if !tail.is_empty() {
                    continue;
                }
                path
            } else {
                new_token.to_string()
            };

            let mut score = 0usize;
            if old.starts_with("a/") && new.starts_with("b/") {
                score += 4;
                if old[2..] == new[2..] {
                    score += 8;
                }
            } else if old == new {
                score += 4;
            }

            if best
                .as_ref()
                .is_none_or(|(best_score, _, _)| score > *best_score)
            {
                best = Some((score, old.to_string(), new));
            }
        }
        let (_, old, new) = best.ok_or_else(|| anyhow::anyhow!("Diff-Kopf ohne zwei Pfade"))?;
        (old, new)
    };

    let old = old.strip_prefix("a/").unwrap_or(&old);
    let new = new.strip_prefix("b/").unwrap_or(&new);
    ensure!(
        !old.is_empty() && !new.is_empty(),
        "Leerer Pfad im Diff-Kopf"
    );
    Ok((old.to_string(), new.to_string()))
}

fn parse_file_path(raw: &str, prefix: &str) -> Result<Option<String>> {
    let path = if raw.starts_with('"') {
        let (path, trailing) = unquote_prefix(raw)?;
        ensure!(
            trailing.is_empty() || trailing.starts_with('\t') || trailing.starts_with(' '),
            "Unerwarteter Rest nach Dateipfad"
        );
        path
    } else {
        match raw.find('\t') {
            Some(tab) => raw[..tab].to_string(),
            None => raw.to_string(),
        }
    };
    ensure!(!path.is_empty(), "Leerer Dateipfad");
    if path == "/dev/null" {
        return Ok(None);
    }
    let path = path.strip_prefix(prefix).unwrap_or(&path);
    let path = path.strip_suffix('\r').unwrap_or(path);
    ensure!(!path.is_empty(), "Leerer Dateipfad");
    Ok(Some(path.to_string()))
}

fn parse_metadata_path(raw: &str) -> Result<String> {
    ensure!(!raw.is_empty(), "Leerer Dateipfad");
    if raw.starts_with('"') {
        let (path, trailing) = unquote_prefix(raw)?;
        ensure!(
            trailing.trim().is_empty(),
            "Unerwarteter Rest nach Dateipfad"
        );
        ensure!(!path.is_empty(), "Leerer Dateipfad");
        Ok(path)
    } else {
        Ok(raw.to_string())
    }
}

fn unquote_prefix(raw: &str) -> Result<(String, &str)> {
    let bytes = raw.as_bytes();
    ensure!(bytes.first() == Some(&b'"'), "Zitat erwartet");
    let mut output = Vec::new();
    let mut index = 1;

    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                let text = String::from_utf8(output)
                    .map_err(|_| anyhow::anyhow!("Pfad ist kein gültiges UTF-8"))?;
                return Ok((text, &raw[index + 1..]));
            }
            b'\\' => {
                index += 1;
                ensure!(index < bytes.len(), "Unvollständige Escape-Sequenz");
                match bytes[index] {
                    b'a' => {
                        output.push(0x07);
                        index += 1;
                    }
                    b'b' => {
                        output.push(0x08);
                        index += 1;
                    }
                    b'f' => {
                        output.push(0x0c);
                        index += 1;
                    }
                    b'n' => {
                        output.push(b'\n');
                        index += 1;
                    }
                    b'r' => {
                        output.push(b'\r');
                        index += 1;
                    }
                    b't' => {
                        output.push(b'\t');
                        index += 1;
                    }
                    b'v' => {
                        output.push(0x0b);
                        index += 1;
                    }
                    b'\\' => {
                        output.push(b'\\');
                        index += 1;
                    }
                    b'"' => {
                        output.push(b'"');
                        index += 1;
                    }
                    b'0'..=b'7' => {
                        let mut value = 0u32;
                        let mut digits = 0;
                        while index < bytes.len()
                            && digits < 3
                            && (b'0'..=b'7').contains(&bytes[index])
                        {
                            value = value * 8 + u32::from(bytes[index] - b'0');
                            index += 1;
                            digits += 1;
                        }
                        ensure!(value <= 255, "Ungültige Oktal-Escape-Sequenz");
                        output.push(value as u8);
                    }
                    b'x' => {
                        ensure!(index + 2 < bytes.len(), "Unvollständige Escape-Sequenz");
                        let high = hex_value(bytes[index + 1])
                            .ok_or_else(|| anyhow::anyhow!("Ungültige Hex-Escape-Sequenz"))?;
                        let low = hex_value(bytes[index + 2])
                            .ok_or_else(|| anyhow::anyhow!("Ungültige Hex-Escape-Sequenz"))?;
                        output.push(high * 16 + low);
                        index += 3;
                    }
                    _ => bail!("Ungültige Escape-Sequenz im Pfad"),
                }
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    bail!("Nicht abgeschlossenes Anführungszeichen im Pfad")
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn validate_mode(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()),
        "Ungültiger Dateimodus: {value}"
    );
    Ok(())
}

fn validate_percent(value: &str) -> Result<()> {
    let digits = value
        .strip_suffix('%')
        .ok_or_else(|| anyhow::anyhow!("Ungültiger Prozentwert: {value}"))?;
    ensure!(
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()),
        "Ungültiger Prozentwert: {value}"
    );
    let percent: u16 = digits
        .parse()
        .map_err(|_| anyhow::anyhow!("Ungültiger Prozentwert: {value}"))?;
    ensure!(percent <= 100, "Ungültiger Prozentwert: {value}");
    Ok(())
}

fn validate_index(value: &str) -> Result<()> {
    let mut parts = value.split_whitespace();
    let hashes = parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("Ungültige index-Zeile"))?;
    let (old, new) = hashes
        .split_once("..")
        .ok_or_else(|| anyhow::anyhow!("Ungültige index-Zeile"))?;
    ensure!(
        !old.is_empty()
            && !new.is_empty()
            && old.bytes().all(|byte| byte.is_ascii_hexdigit())
            && new.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Ungültige index-Zeile"
    );
    if let Some(mode) = parts.next() {
        validate_mode(mode)?;
    }
    ensure!(parts.next().is_none(), "Ungültige index-Zeile");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multiple_files_and_hunks_with_new_line_numbers() {
        let input = "\
diff --git a/src/a.ts b/src/a.ts
index 1111111..2222222 100644
--- a/src/a.ts
+++ b/src/a.ts
@@ -10,4 +10,5 @@ function a() {
 context1
-old
+new1
+new2
 context2
 context3
@@ -40,2 +41,3 @@
 context4
+new3
 context5
diff --git a/src/b.rs b/src/b.rs
--- a/src/b.rs
+++ b/src/b.rs
@@ -1 +1 @@
-old
+new
";

        let files = parse(input).unwrap();
        assert_eq!(files.len(), 2);

        let first = &files[0];
        assert_eq!(first.path, "src/a.ts");
        assert_eq!(first.language, Language::TypeScript);
        let added: Vec<(u32, &str)> = first
            .added
            .iter()
            .map(|line| (line.number, line.text.as_str()))
            .collect();
        assert_eq!(added, vec![(11, "new1"), (12, "new2"), (42, "new3")]);
        assert!(first.patch.contains(" context1\n"));
        assert!(first.patch.contains("@@ -10,4 +10,5 @@ function a() {\n"));
        assert!(first.patch.contains("-old\n"));
        assert!(
            first
                .patch
                .starts_with("diff --git a/src/a.ts b/src/a.ts\n")
        );

        let second = &files[1];
        assert_eq!(second.path, "src/b.rs");
        assert_eq!(second.language, Language::Rust);
        assert_eq!(second.added.len(), 1);
        assert_eq!(second.added[0].number, 1);
        assert_eq!(second.added[0].text, "new");
        assert!(second.patch.contains("@@ -1 +1 @@\n"));
    }

    #[test]
    fn handles_no_newline_markers_and_default_counts() {
        let input = "\
diff --git a/a.js b/a.js
--- a/a.js
+++ b/a.js
@@ -5 +5 @@
-old
\\ No newline at end of file
+new
\\ No newline at end of file
@@ -9 +9,2 @@
 keep
+added
";

        let files = parse(input).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].language, Language::JavaScript);
        let added: Vec<(u32, &str)> = files[0]
            .added
            .iter()
            .map(|line| (line.number, line.text.as_str()))
            .collect();
        assert_eq!(added, vec![(5, "new"), (10, "added")]);
        assert!(files[0].patch.contains("\\ No newline at end of file\n"));
        assert!(files[0].patch.contains(" keep\n"));
    }

    #[test]
    fn handles_quoted_paths_spaces_and_escapes() {
        let quoted = "\
diff --git \"a/dir/with space/\\\"quoted\\\".ts\" \"b/dir/with space/\\\"quoted\\\".ts\"
--- \"a/dir/with space/\\\"quoted\\\".ts\"
+++ \"b/dir/with space/\\\"quoted\\\".ts\"
@@ -1 +1 @@
-old
+new
diff --git \"a/caf\\303\\251.ts\" \"b/caf\\303\\251.ts\"
--- \"a/caf\\303\\251.ts\"
+++ \"b/caf\\303\\251.ts\"
@@ -1 +1 @@
-old
+new
diff --git a/dir/my file.ts b/dir/my file.ts
--- a/dir/my file.ts
+++ b/dir/my file.ts
@@ -1 +1 @@
-old
+new
";
        let files = parse(quoted).unwrap();
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["dir/with space/\"quoted\".ts", "café.ts", "dir/my file.ts"]
        );
        assert!(
            files
                .iter()
                .all(|file| file.language == Language::TypeScript)
        );
        assert!(files.iter().all(|file| file.added.len() == 1));
    }

    #[test]
    fn handles_binary_deleted_renamed_and_mode_only_files() {
        let input = "\
diff --git a/old.ts b/new-name.ts
similarity index 80%
rename from old.ts
rename to new-name.ts
index 1111111..2222222 100644
--- a/old.ts
+++ b/new-name.ts
@@ -1,2 +1,2 @@
 keep
-old
+new
diff --git a/pure-old.rs b/pure-new.rs
similarity index 100%
rename from pure-old.rs
rename to pure-new.rs
diff --git a/gone.php b/gone.php
deleted file mode 100644
index 1111111..0000000
--- a/gone.php
+++ /dev/null
@@ -1 +0,0 @@
-<?php
diff --git a/image.png b/image.png
new file mode 100644
index 0000000..1111111
Binary files /dev/null and b/image.png differ
diff --git a/blob.rs b/blob.rs
index 1111111..2222222 100644
GIT binary patch
literal 4
LcmZQzU|<0R00031
diff --git a/empty.txt b/empty.txt
new file mode 100644
index 0000000..e69de29
diff --git a/tool.sh b/tool.sh
old mode 100644
new mode 100755
";
        let files = parse(input).unwrap();
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["new-name.ts", "pure-new.rs", "empty.txt", "tool.sh"]
        );
        assert_eq!(files[0].language, Language::TypeScript);
        assert_eq!(files[0].added.len(), 1);
        assert_eq!(files[0].added[0].number, 2);
        assert_eq!(files[0].added[0].text, "new");
        assert_eq!(files[1].language, Language::Rust);
        assert!(files[1].added.is_empty());
        assert!(files[1].patch.contains("rename to pure-new.rs\n"));
        assert_eq!(files[2].language, Language::Unknown);
        assert_eq!(files[3].language, Language::Unknown);
    }

    #[test]
    fn detects_all_supported_extensions() {
        let cases = [
            ("a.ts", Language::TypeScript),
            ("a.tsx", Language::TypeScript),
            ("a.mts", Language::TypeScript),
            ("a.cts", Language::TypeScript),
            ("a.js", Language::JavaScript),
            ("a.jsx", Language::JavaScript),
            ("a.mjs", Language::JavaScript),
            ("a.cjs", Language::JavaScript),
            ("a.php", Language::Php),
            ("a.rs", Language::Rust),
            ("a.txt", Language::Unknown),
            ("Makefile", Language::Unknown),
        ];
        for (path, expected) in cases {
            let input = format!(
                "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -0,0 +1 @@\n+x\n"
            );
            let files = parse(&input).unwrap();
            assert_eq!(files.len(), 1, "path: {path}");
            assert_eq!(files[0].language, expected, "path: {path}");
        }
    }

    #[test]
    fn accepts_empty_diff_preamble_and_crlf() {
        assert!(parse("").unwrap().is_empty());
        assert!(parse("\n \n").unwrap().is_empty());

        let with_preamble = "\
commit 1234567
Author: Test <test@example.com>

    Message

diff --git a/a.ts b/a.ts
--- a/a.ts
+++ b/a.ts
@@ -0,0 +1 @@
+new
";
        let files = parse(with_preamble).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "a.ts");

        let crlf = "diff --git a/a.ts b/a.ts\r\n--- a/a.ts\r\n+++ b/a.ts\r\n@@ -1 +1 @@\r\n-old\r\n+new\r\n";
        let files = parse(crlf).unwrap();
        assert_eq!(files[0].added[0].text, "new");
        assert_eq!(files[0].path, "a.ts");
        assert!(files[0].patch.contains("@@ -1 +1 @@\n"));
    }

    #[test]
    fn rejects_malformed_diffs() {
        let cases = [
            "not a diff",
            "diff --git",
            "diff --git a/a.ts b/a.ts",
            "diff --git a/a.ts b/a.ts\n--- a/a.ts\n",
            "diff --git a/a.ts b/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\n-a\n+b\n",
            "diff --git a/a.ts b/a.ts\n@@ -1 +1 @@\n-a\n+b\n",
            "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n",
            "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ bad @@\n-a\n+b\n",
            "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1,2 +1,2 @@\n context\n",
            "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\n-old\n+new\n+extra\n",
            "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\n-old\nxnew\n",
            "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\nü\n",
            "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -0,2 +0,2 @@\n-a\n-b\n",
            "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1,0 +0,0 @@\n",
            "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\n\\ No newline at end of file\n-a\n+b\n",
            "diff --git a/a.ts b/a.ts\ngarbage\n--- a/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\n-a\n+b\n",
            "diff --git \"a/a.ts\" \"b/a.ts\n--- \"a/a.ts\"\n+++ \"b/a.ts\"\n@@ -1 +1 @@\n-a\n+b\n",
            "diff --git \"a/a.ts\" \"b/a\\q.ts\"\n--- \"a/a.ts\"\n+++ \"b/a\\q.ts\"\n@@ -1 +1 @@\n-a\n+b\n",
            "diff --git a/a.ts b/a.ts\nindex nope\n--- a/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\n-a\n+b\n",
        ];
        for case in cases {
            assert!(parse(case).is_err(), "should reject: {case:?}");
        }
    }
}
