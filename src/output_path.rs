use std::path::Path;

fn image_extension(ext: &str) -> bool {
    [
        "png", "jpg", "jpeg", "jpe", "jfif", "gif", "bmp", "webp", "tif", "tiff", "svg", "svgz",
        "ico", "avif", "heif", "heic", "tga", "pbm", "pgm", "ppm", "pnm", "xbm", "xpm",
    ]
    .iter()
    .any(|known| ext.eq_ignore_ascii_case(known))
}

pub fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(image_extension)
}

// A drive prefix includes its separator. This distinguishes C:\file from
// drive-relative C:file, and covers verbatim disk paths from canonicalize().
fn drive_root(text: &str) -> Option<usize> {
    let path = text.strip_prefix(r"\\?\").unwrap_or(text);
    match path.as_bytes() {
        [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic() => {
            Some(text.len() - path.len() + 3)
        }
        _ => None,
    }
}

fn local_path(text: &str) -> Option<&Path> {
    if text.chars().any(char::is_control) || text.contains("://") || text.starts_with('~') {
        return None;
    }
    let drive = drive_root(text).is_some();
    // Keep network shares and device names out of clickable output.
    if !drive && matches!(text.as_bytes(), [b'/' | b'\\', b'/' | b'\\', ..]) {
        return None;
    }
    let path = Path::new(text);
    (drive || text.starts_with('/') || !is_image(path)).then_some(path)
}

pub fn selected_image(text: &str) -> Option<&Path> {
    let mut text = text.trim();
    if let Some(quote @ ('"' | '\'' | '`')) = text.chars().next() {
        text = text.strip_prefix(quote)?.strip_suffix(quote)?;
    }
    local_path(text).filter(|path| is_image(path))
}

fn starts_path(c: char) -> bool {
    c.is_whitespace() || r#"=:,;([{<"'`|"#.contains(c)
}

fn ends_path(c: char) -> bool {
    c.is_whitespace() || r#"=,;:)]}>!?"'`|"#.contains(c)
}

// An unquoted absolute path can contain spaces. Keep compound suffixes
// intact and allow sentence punctuation after the final extension.
fn unquoted_path(text: &str) -> Option<&str> {
    for (dot, _) in text.match_indices('.') {
        let ext = &text[dot + 1..];
        let len = ext.bytes().take_while(u8::is_ascii_alphanumeric).count();
        if len > 0
            && ext[len..]
                .trim_start_matches('.')
                .chars()
                .next()
                .is_none_or(ends_path)
        {
            return Some(&text[..dot + 1 + len]);
        }
    }
    // An extensionless drive path would otherwise be split at the colon.
    let root = drive_root(text)?;
    let name = text[root..].split(ends_path).next()?;
    (!name.is_empty()).then_some(&text[..root + name.len()])
}

fn candidate_at(line: &str, byte: usize) -> Option<&str> {
    let (before, after) = line.split_at_checked(byte)?;
    if let Some((start, quote)) = before.rmatch_indices(['"', '\'', '`']).next() {
        if before[..start].chars().next_back().is_none_or(starts_path) {
            let end = byte + after.find(quote)?;
            return (byte < end).then_some(&line[start + 1..end]);
        }
    }

    let mut root_end = 0;
    let mut starts = line
        .char_indices()
        .filter_map(|(start, ch)| {
            if start < root_end {
                return None;
            }
            let prev = line[..start].chars().next_back();
            if !prev.is_none_or(starts_path) {
                return None;
            }
            let text = &line[start..];
            if let Some(len) = drive_root(text) {
                // Do not count the slash in C:/ as a second path.
                root_end = start + len;
                return Some(start);
            }
            (ch == '/' && !text.starts_with("//")).then_some(start)
        })
        .peekable();
    while let Some(start) = starts.next_if(|&start| start <= byte) {
        let end = starts.peek().copied().unwrap_or(line.len());
        if let Some(path) = unquoted_path(&line[start..end]).filter(|p| byte < start + p.len()) {
            return Some(path);
        }
    }

    // Bare filenames and relative paths end at the next token boundary.
    let left = before.rsplit(starts_path).next()?;
    let right = after.split(ends_path).next()?.trim_end_matches('.');
    (!right.is_empty()).then_some(&line[byte - left.len()..byte + right.len()])
}

pub fn path_at(line: &str, byte: usize) -> Option<&Path> {
    // A drive embedded in a file:///C:/... URI is not a separate link.
    let prefix = line
        .get(..byte)?
        .rsplit(|c| c != ':' && starts_path(c))
        .next()?;
    if prefix.contains("://") {
        return None;
    }
    let text = candidate_at(line, byte)?;
    let path = local_path(text)?;
    (path.extension().is_some() || text.contains(['/', '\\'])).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_paths_keep_the_drive_letter_when_clicked_or_selected() {
        let line = r#"완료=[C:\프로젝트 폴더\결과 1.PNG,d:/logs/build 2.txt] "D:\a,b\test.json" 'C:/my pics/한 글.jpg' \\?\E:\local\plot.webp, F:\src\README"#;
        for text in [
            r"C:\프로젝트 폴더\결과 1.PNG",
            "d:/logs/build 2.txt",
            r"D:\a,b\test.json",
            "C:/my pics/한 글.jpg",
            r"\\?\E:\local\plot.webp",
            r"F:\src\README",
        ] {
            let start = line.find(text).unwrap();
            for (offset, _) in text.char_indices() {
                let found = path_at(line, start + offset).unwrap();
                assert_eq!(found.as_os_str(), text, "{text} at byte {offset}");
            }
            assert_eq!(path_at(line, start + text.len()), None);
        }
        let image = r"C:\한국어 폴더\plot.png";
        assert_eq!(selected_image(image), Some(Path::new(image)));
        assert_eq!(
            selected_image(&format!(r#""{image}""#)),
            Some(Path::new(image))
        );
        assert_eq!(selected_image(r"C:relative.png"), None);
    }

    #[test]
    fn drive_links_do_not_match_urls_or_network_paths() {
        for text in [
            "file:///C:/work/log.txt",
            "https://host/C:/job.png",
            r"\\server\share\test.json",
            r"\\.\volume\file.png",
            r"\\?\UNC\server\share\file.png",
        ] {
            assert_eq!(selected_image(text), None);
            for (byte, _) in text.char_indices() {
                assert_eq!(path_at(text, byte), None, "{text} at byte {byte}");
            }
        }
    }

    #[test]
    fn exact_selection_preserves_literal_names_and_rejects_non_images() {
        let path = "/user/test/결과 $rev; [1].PNG";
        assert_eq!(selected_image(path), Some(Path::new(path)));
        assert_eq!(
            selected_image(&format!("  '{path}'\n")),
            Some(Path::new(path))
        );
        for text in [
            "image.png",
            "../a.png",
            "~/a.png",
            "file:///tmp/a.png",
            "/log.txt",
            "/one\n/two.png",
        ] {
            assert_eq!(selected_image(text), None);
        }
    }

    #[test]
    fn click_finds_only_the_image_covering_the_requested_byte() {
        let paths = [
            "/tmp/한 글.webp",
            "/tmp/plot(2).JPEG",
            "/tmp/file $x; 3.tiff",
        ];
        let line = format!(
            "그림=[{},{}] next=\"{}\". done",
            paths[0], paths[1], paths[2]
        );
        for path in paths {
            let start = line.find(path).unwrap();
            let end = start + path.len();
            for (offset, _) in path.char_indices() {
                assert_eq!(path_at(&line, start + offset), Some(Path::new(path)));
            }
            assert_eq!(path_at(&line, end), None);
        }
        for line in [
            "https://host/a.png",
            "file:///tmp/a.jpg",
            "dir/a.gif",
            "https://host/a.json",
            "file:///tmp/log.txt",
        ] {
            assert!(
                line.char_indices().all(|(i, _)| path_at(line, i).is_none()),
                "{line}"
            );
        }
        assert_eq!(path_at("/tmp/a.png.", 10), None);
        assert_eq!(path_at("/tmp/a.png.", 9), Some(Path::new("/tmp/a.png")));
    }

    #[test]
    fn text_paths_keep_spaces_and_respect_neighboring_links() {
        let line = r#"완료=[/tmp/결과 1.JsOn,/tmp/plot.png] "한 글.txt" 다음=logs/run.log, /tmp/a.png.bak."#;
        for text in [
            "/tmp/결과 1.JsOn",
            "/tmp/plot.png",
            "한 글.txt",
            "logs/run.log",
            "/tmp/a.png.bak",
        ] {
            let start = line.find(text).unwrap();
            for (offset, _) in text.char_indices() {
                let path = path_at(line, start + offset).unwrap();
                assert_eq!(path, Path::new(text));
                assert_eq!(is_image(path), text == "/tmp/plot.png");
            }
            assert_eq!(path_at(line, start + text.len()), None);
        }
    }
}
