use crate::buffer::Buffer;
use crate::editor::{Editor, Mode, Panel};
use crate::file::ScriptFile;
use crate::language::{format_buffer, Syntax};
use crate::screen::View;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::style::Color;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("flatcode-test-{}-{id}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("{e}"),
            }
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn editor(text: &str, mode: Mode) -> Editor {
    Editor::new(
        ScriptFile {
            path: None,
            original: Some(text.into()),
        },
        mode,
    )
}

fn modified(e: &mut Editor, code: KeyCode, modifiers: KeyModifiers) {
    e.handle(Event::Key(KeyEvent::new(code, modifiers)), 10);
}

fn key(e: &mut Editor, code: KeyCode) {
    modified(e, code, KeyModifiers::NONE)
}
fn ctrl(e: &mut Editor, c: char) {
    modified(e, KeyCode::Char(c), KeyModifiers::CONTROL)
}
fn typed(e: &mut Editor, s: &str) {
    for c in s.chars() {
        key(e, KeyCode::Char(c));
    }
}
fn paste(e: &mut Editor, s: &str) {
    e.handle(Event::Paste(s.into()), 10)
}
fn prompt_value(e: &mut Editor, s: &Path) {
    paste(e, s.to_str().unwrap());
    key(e, KeyCode::Enter);
}

#[test]
fn grapheme_edits_keep_crlf_and_preferred_screen_column() {
    let mut b = Buffer::new("한\te\u{301}👩‍💻\r\nx\r\n한\tworld".into());
    b.go(b.end(0), false);
    assert_eq!(b.column(), 7);
    b.vertical(1, false);
    assert_eq!(b.column(), 1);
    b.vertical(1, false);
    assert_eq!(b.column(), 7);
    b.go(b.start(1), false);
    b.delete(true);
    assert_eq!(b.rows(), 2);
    b.delete(true);
    assert_eq!(b.text(), "한\te\u{301}x\r\n한\tworld");
    b.undo();
    b.undo();
    assert_eq!(b.text(), "한\te\u{301}👩‍💻\r\nx\r\n한\tworld");
    b.redo();
    assert_eq!(b.row(), 0);
}

#[test]
fn lexer_colors_and_completion_follow_multiline_context() {
    let s = "/* PRI\nPRI */\nname = \"x\nPRI\" // PRI\nlocal_count=10\nlo\nPRI";
    let syntax = Syntax::new(s);
    let ink = |value: &str| {
        syntax
            .tokens
            .iter()
            .find(|t| t.piece.text(s) == value)
            .unwrap()
            .color
    };
    assert_eq!(ink("/* PRI\nPRI */"), Color::DarkGrey);
    assert_eq!(ink("\"x\nPRI\""), Color::Green);
    assert_eq!(ink("10"), Color::Yellow);
    for (at, _) in s.match_indices("PRI").take(4) {
        assert!(syntax.complete(s, at + 3).is_none());
    }
    assert_eq!(
        syntax
            .complete(s, s.rfind("lo").unwrap() + 2)
            .unwrap()
            .choices,
        ["local_count", "loop"]
    );
    assert_eq!(
        syntax.complete(s, s.len()).unwrap().choices,
        ["PRINT", "PRINTF"]
    );
    let open = "x=1\n/* unfinished\nPRI";
    assert!(Syntax::new(open).complete(open, open.len()).is_none());
    let keyword = "oth";
    assert_eq!(
        Syntax::new(keyword)
            .complete(keyword, keyword.len())
            .unwrap()
            .choices,
        ["otherwise"]
    );
}

#[test]
fn accepting_completion_replaces_the_whole_token_and_undo_restores_it() {
    let mut e = editor("PRIold()", Mode::Standard);
    e.buffer.go(3, false);
    key(&mut e, KeyCode::Tab);
    assert!(e.completion.is_some());
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.buffer.text(), "PRINTF()");
    assert_eq!(e.buffer.cursor(), 6);
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), "PRIold()");
    assert_eq!(e.buffer.cursor(), 3);
}

#[test]
fn formatting_is_an_undoable_edit_and_partial_tokens_are_preserved() {
    let s = "if true then\r\nPRINT(\"가  나\",2)\r\nend";
    let mut b = Buffer::new(s.into());
    b.go(s.find('2').unwrap(), false);
    assert_eq!(format_buffer(&mut b), Ok(true));
    assert_eq!(b.text(), "if true then\r\n    PRINT(\"가  나\", 2)\r\nend");
    assert!(b.text()[b.cursor()..].starts_with('2'));
    assert_eq!(format_buffer(&mut b), Ok(false));
    b.undo();
    assert_eq!(b.text(), s);
    let mut invalid = Buffer::new("PRINT(\"unfinished".into());
    assert!(format_buffer(&mut invalid)
        .unwrap_err()
        .contains("line 1, column 7"));
    assert_eq!(invalid.revision, 0);
}

#[test]
fn newline_and_paste_use_the_documents_line_ending() {
    let mut e = editor("if true then\r\nend", Mode::Standard);
    key(&mut e, KeyCode::End);
    key(&mut e, KeyCode::Enter);
    paste(&mut e, "x\ny");
    assert_eq!(e.buffer.text(), "if true then\r\n    x\r\ny\r\nend");
    ctrl(&mut e, 'z');
    ctrl(&mut e, 'z');
    assert!(!e.file.dirty(e.buffer.text()));
}

#[test]
fn standard_selection_clipboard_and_wrapping_search() {
    let mut e = editor("하나 둘 하나", Mode::Standard);
    for _ in 0..2 {
        modified(&mut e, KeyCode::Right, KeyModifiers::SHIFT)
    }
    ctrl(&mut e, 'x');
    assert_eq!(e.buffer.text(), " 둘 하나");
    ctrl(&mut e, 'v');
    assert_eq!(e.buffer.text(), "하나 둘 하나");
    ctrl(&mut e, 'f');
    typed(&mut e, "하나");
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.buffer.cursor(), "하나 둘 ".len());
    key(&mut e, KeyCode::F(3));
    assert_eq!(e.buffer.cursor(), 0);
}

#[test]
fn vi_edits_whole_lines_including_an_unterminated_last_line() {
    let mut e = editor("first\r\nlast", Mode::ViNormal);
    typed(&mut e, "Gyyggp");
    assert_eq!(e.buffer.text(), "first\r\nlast\r\nlast");
    typed(&mut e, "Gdd");
    assert_eq!(e.buffer.text(), "first\r\nlast");
    typed(&mut e, "u");
    assert_eq!(e.buffer.text(), "first\r\nlast\r\nlast");
    typed(&mut e, "ggA!");
    key(&mut e, KeyCode::Esc);
    typed(&mut e, "x");
    assert_eq!(e.buffer.line(0), "first");
    key(&mut e, KeyCode::F(2));
    assert!(e.mode == Mode::Standard);
}

#[test]
fn open_and_quit_wait_for_unsaved_edits_including_an_untitled_save() {
    let dir = Scratch::new();
    let first = dir.path("first.tee");
    let second = dir.path("second.tee");
    fs::write(&second, "x=2").unwrap();
    let mut e = Editor::new(ScriptFile::default(), Mode::Standard);
    paste(&mut e, "한글");
    ctrl(&mut e, 'q');
    assert!(matches!(e.panel, Panel::Confirm(_)));
    key(&mut e, KeyCode::Esc);
    assert!(!e.quit);
    ctrl(&mut e, 'o');
    prompt_value(&mut e, &second);
    typed(&mut e, "s");
    prompt_value(&mut e, &first);
    assert_eq!(fs::read_to_string(first).unwrap(), "한글");
    assert_eq!(e.buffer.text(), "x=2");
    paste(&mut e, "unsaved");
    fs::write(&second, "external").unwrap();
    ctrl(&mut e, 'q');
    typed(&mut e, "s");
    assert!(!e.quit);
    assert!(e.file.dirty(e.buffer.text()));
    assert_eq!(fs::read_to_string(second).unwrap(), "external");
}

#[test]
fn save_does_not_overwrite_a_newly_occupied_path() {
    let dir = Scratch::new();
    let path = dir.path("new.tee");
    let mut file = ScriptFile::open(path.clone()).unwrap();
    fs::write(&path, "other").unwrap();
    assert!(file.save(path.clone(), "my script").is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "other");
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn save_through_a_symlink_preserves_the_link_mode_and_mixed_endings() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = Scratch::new();
    let path = dir.path("actual.tee");
    let link = dir.path("linked.tee");
    let source = "a\r\nb\nc\r";
    fs::write(&path, source).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
    symlink(&path, &link).unwrap();
    let mut file = ScriptFile::open(link.clone()).unwrap();
    file.save(link.clone(), &format!("{source}d")).unwrap();
    assert!(link.is_symlink());
    assert_eq!(fs::read_to_string(&path).unwrap(), "a\r\nb\nc\rd");
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o750
    );
}

#[test]
fn viewport_clips_wide_text_and_never_replays_file_controls() {
    let mut e = editor("1234567한글\t👩‍💻\n\x1b]0;injected\x07\nPRI", Mode::Standard);
    let mut view = View::default();
    e.buffer.go(e.buffer.text().len(), false);
    key(&mut e, KeyCode::Tab);
    for size in [(1, 1), (1, 3), (2, 4), (9, 5), (40, 8)] {
        let mut frame = Vec::new();
        view.draw(&mut frame, &e, size, true).unwrap();
        assert!(!String::from_utf8(frame)
            .unwrap()
            .contains("\x1b]0;injected"));
    }
}

#[test]
fn vi_undo_reverts_the_typed_run_and_typing_after_save_starts_another() {
    let dir = Scratch::new();
    let path = dir.path("typed.tee");
    let mut e = Editor::new(ScriptFile::open(path.clone()).unwrap(), Mode::ViNormal);
    typed(&mut e, "iPRINT");
    ctrl(&mut e, 's');
    typed(&mut e, "(42)");
    key(&mut e, KeyCode::Esc);
    typed(&mut e, "u");
    assert_eq!(e.buffer.text(), "PRINT");
    assert!(!e.file.dirty(e.buffer.text()));
    typed(&mut e, "u");
    assert_eq!(e.buffer.text(), "");
    assert_eq!(fs::read_to_string(path).unwrap(), "PRINT");
}

#[test]
fn replace_all_and_line_indentation_keep_their_undo_boundaries() {
    let mut e = editor("x=1\r\nx=2\r\n", Mode::Standard);
    ctrl(&mut e, 'a');
    key(&mut e, KeyCode::Tab);
    assert_eq!(e.buffer.text(), "    x=1\r\n    x=2\r\n");
    key(&mut e, KeyCode::BackTab);
    assert_eq!(e.buffer.text(), "x=1\r\nx=2\r\n");
    key(&mut e, KeyCode::F(5));
    typed(&mut e, "x");
    key(&mut e, KeyCode::Enter);
    typed(&mut e, "count");
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.buffer.text(), "count=1\r\ncount=2\r\n");
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), "x=1\r\nx=2\r\n");
}

#[test]
fn newline_dedents_else_and_end_as_a_single_edit() {
    let mut e = editor("if true then\n    else", Mode::Standard);
    modified(&mut e, KeyCode::End, KeyModifiers::CONTROL);
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.buffer.text(), "if true then\nelse\n    ");
    typed(&mut e, "end");
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.buffer.text(), "if true then\nelse\nend\n");
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), "if true then\nelse\n    end");
}

#[test]
fn concurrent_saves_from_the_same_original_leave_one_complete_winner() {
    use std::sync::{Arc, Barrier};
    let dir = Scratch::new();
    let path = dir.path("shared.tee");
    fs::write(&path, "original").unwrap();
    let ready = Arc::new(Barrier::new(2));
    let writers = ["first", "second"].map(|value| {
        let path = path.clone();
        let ready = ready.clone();
        std::thread::spawn(move || {
            let mut file = ScriptFile::open(path.clone()).unwrap();
            ready.wait();
            file.save(path, value).ok().map(|()| value)
        })
    });
    let winners: Vec<_> = writers
        .into_iter()
        .filter_map(|w| w.join().unwrap())
        .collect();
    assert_eq!(winners.len(), 1);
    assert_eq!(fs::read_to_string(path).unwrap(), winners[0]);
}
