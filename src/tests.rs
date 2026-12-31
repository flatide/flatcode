use crate::buffer::{Buffer, Side};
use crate::editor::{Editor, Mode, Panel};
use crate::execution::{DebugPane, Execution, State};
use crate::file::{path_key, Encoding, ScriptFile};
use crate::language::{format_buffer, matching_bracket, Language, Syntax};
use crate::screen::{Update, View};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::style::Color;
use propertee_cli::args::Options;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

mod nested_debug;
mod nested_imports;

pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) fn new() -> Self {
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

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn editor(text: &str, mode: Mode) -> Editor {
    editor_for(None, text, mode)
}

fn editor_for(name: Option<&str>, text: &str, mode: Mode) -> Editor {
    Editor::new(
        ScriptFile {
            path: name.map(PathBuf::from),
            original: Some(text.into()),
            ..ScriptFile::default()
        },
        mode,
    )
}

fn modified(e: &mut Editor, code: KeyCode, modifiers: KeyModifiers) {
    e.handle(Event::Key(KeyEvent::new(code, modifiers)), 10, || {
        Err(std::io::ErrorKind::NotConnected.into())
    });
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
    e.handle(Event::Paste(s.into()), 10, || {
        panic!("bracketed paste queried the desktop")
    });
}

fn system_paste(e: &mut Editor, value: &str) {
    e.handle(
        Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
        10,
        || Ok(value.into()),
    );
}
fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}
fn prompt_value(e: &mut Editor, s: &Path) {
    paste(e, s.to_str().unwrap());
    key(e, KeyCode::Enter);
}

fn rendered(
    view: &mut View,
    e: &mut Editor,
    (width, height): (u16, u16),
    colors: bool,
) -> vt100::Screen {
    let mut frame = Vec::new();
    view.draw(&mut frame, e, (width, height), colors).unwrap();
    let mut terminal = vt100::Parser::new(height.try_into().unwrap(), width.try_into().unwrap(), 0);
    terminal.process(&frame);
    terminal.screen().clone()
}

// A remote terminal keeps all prior cells. Compare its accumulated output
// after each move with drawing the same editor into a blank terminal.
fn check_incremental_frames(
    e: &mut Editor,
    size: (u16, u16),
    keys: impl IntoIterator<Item = KeyCode>,
) {
    let mut terminal =
        vt100::Parser::new(size.1.try_into().unwrap(), size.0.try_into().unwrap(), 0);
    let mut view = View::default();
    let mut frame = Vec::new();
    view.draw(&mut frame, e, size, true).unwrap();
    terminal.process(&frame);
    let full_len = frame.len();
    let mut partial = false;
    for code in keys {
        let input = Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(view.repeat_key(e, &input).is_some());
        view.handle(e, input, size);
        frame.clear();
        view.draw_frame(&mut frame, e, size, true, true).unwrap();
        partial |= !frame.is_empty() && frame.len() < full_len / 2;
        terminal.process(&frame);
        let actual = terminal.screen();
        let expected = rendered(&mut View::default(), e, size, true);
        assert_eq!(actual.cursor_position(), expected.cursor_position());
        assert_eq!(actual.hide_cursor(), expected.hide_cursor());
        assert_eq!(actual.cursor_style(), expected.cursor_style());
        for y in 0..size.1 {
            for x in 0..size.0 {
                assert_eq!(
                    actual.cell(y, x),
                    expected.cell(y, x),
                    "{code:?} at {x},{y}"
                );
            }
        }
    }
    assert!(partial, "input always sent full frames");
}

#[test]
fn navigation_frames_preserve_tabs_gutters_and_brackets_when_scrolling_both_ways() {
    let source = "[\n  \"한글\",\n  2\n]\n(\n  \"가나다\"\n)\nlast";
    let mut e = editor_for(Some("scroll.tee"), source, Mode::Standard);
    ctrl(&mut e, 'n');
    e.select_tab(0);
    let keys = [KeyCode::Down; 7].into_iter().chain([KeyCode::Up; 7]);
    check_incremental_frames(&mut e, (42, 7), keys);
}

#[test]
fn navigation_frames_follow_wide_text_with_and_without_wrapping() {
    let source = "(한글1234567890\t가나다라마바사아자차카타파하)e\u{301}";
    for wrap in [false, true] {
        let mut e = editor(source, Mode::ViNormal);
        e.wrap_source = wrap;
        let keys = [KeyCode::Char('l'); 32]
            .into_iter()
            .chain([KeyCode::Char('h'); 32]);
        check_incremental_frames(&mut e, (18, 4), keys);
    }
}

#[test]
fn navigation_frames_erase_the_previous_signature_popup() {
    let mut e = editor_for(Some("hint.tee"), "\nreturn 1", Mode::Standard);
    typed(&mut e, "SUBSTRING(");
    assert!(e.signature.is_some());
    check_incremental_frames(&mut e, (48, 7), [KeyCode::Left; 3]);
    assert!(e.signature.is_none());
}

#[test]
fn incremental_edits_match_full_render_after_scrolling_and_recoloring() {
    let text = "(한글)\nvalue = 1234 + 2\nPRINT(12)\n".repeat(8);
    for split in [false, true] {
        for wrap in [false, true] {
            let mut e = editor_for(Some("scroll.tee"), &text, Mode::Standard);
            e.wrap_source = wrap;
            if split {
                ctrl(&mut e, '\\');
            }
            let keys = [KeyCode::Down; 12]
                .into_iter()
                .chain([KeyCode::Up; 5])
                .chain("/*한글*/012345678901234567890".chars().map(KeyCode::Char))
                .chain([KeyCode::Backspace; 24])
                .chain([KeyCode::Left, KeyCode::Delete, KeyCode::Right, KeyCode::Up]);
            check_incremental_frames(&mut e, (49, 10), keys);
        }
    }
}

#[test]
fn type_ahead_preserves_vi_insert_undo_and_signature_hints() {
    for mode in [Mode::Standard, Mode::ViInsert] {
        let mut e = editor_for(Some("hint.tee"), "next\r\n한글\nlast", mode);
        e.buffer.breakpoints.insert(2);
        typed(&mut e, "S");
        let keys = "UBSTRING("
            .chars()
            .map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT))
            .collect::<Vec<_>>();
        e.type_ahead(&keys);
        assert!(e.signature.is_some());
        assert_eq!(e.buffer.line(0), "SUBSTRING(next");
        assert_eq!(e.buffer.line(1), "한글");
        assert_eq!(e.buffer.line(2), "last");
        if mode == Mode::ViInsert {
            key(&mut e, KeyCode::Esc);
            typed(&mut e, "u");
        } else {
            ctrl(&mut e, 'z');
        }
        assert_eq!(e.buffer.text(), "next\r\n한글\nlast");
        assert!(e.buffer.breakpoints.contains(&2));
    }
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
    b.undo(1);
    b.undo(1);
    assert_eq!(b.text(), "한\te\u{301}👩‍💻\r\nx\r\n한\tworld");
    b.redo(1);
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
        assert!(syntax.complete(s, at + 3, None).is_none());
    }
    assert_eq!(
        syntax
            .complete(s, s.rfind("lo").unwrap() + 2, None)
            .unwrap()
            .choices,
        ["local_count", "loop"]
    );
    assert_eq!(
        syntax.complete(s, s.len(), None).unwrap().choices,
        ["PRINT", "PRINTF"]
    );
    let open = "x=1\n/* unfinished\nPRI";
    assert!(Syntax::new(open).complete(open, open.len(), None).is_none());
    let keyword = "oth";
    assert_eq!(
        Syntax::new(keyword)
            .complete(keyword, keyword.len(), None)
            .unwrap()
            .choices,
        ["otherwise"]
    );
}

#[test]
fn progress_has_builtin_color_only_as_a_complete_identifier() {
    let source = r#"PROGRESS("PROGRESS") PROGRESS_TOTAL // PROGRESS"#;
    let syntax = Syntax::new(source);
    let color = |name: &str| {
        syntax
            .tokens
            .iter()
            .find(|token| token.piece.text(source) == name)
            .unwrap()
            .color
    };
    assert_eq!(color("PROGRESS"), Color::Cyan);
    assert_eq!(color(r#""PROGRESS""#), Color::Green);
    assert_eq!(color("PROGRESS_TOTAL"), Color::Reset);
    assert_eq!(color("// PROGRESS"), Color::DarkGrey);
}

#[test]
fn handler_keywords_and_thread_builtins_are_highlighted_and_completed() {
    let source = "onerror onstop on error stop STOP_THREAD KILL_THREAD";
    let colors: Vec<_> = Syntax::new(source)
        .tokens
        .iter()
        .filter(|t| t.piece.text(source) != " ")
        .map(|t| t.color)
        .collect();
    use Color::{Cyan, Magenta, Reset};
    assert_eq!(colors, [Magenta, Magenta, Reset, Reset, Reset, Cyan, Cyan]);

    for (prefix, expected) in [
        ("on", &["onerror", "onstop"][..]),
        ("STOP_", &["STOP_THREAD"][..]),
        ("KILL_", &["KILL_THREAD"][..]),
    ] {
        let choices = Syntax::new(prefix)
            .complete(prefix, prefix.len(), None)
            .unwrap();
        assert_eq!(choices.choices, expected);
    }
}

#[test]
fn tab_lists_functions_from_the_imported_version_even_in_an_incomplete_call() {
    let dir = Scratch::new();
    fs::create_dir(dir.path("module")).unwrap();
    fs::write(dir.path("module/test.1.tee"), "function old() do end").unwrap();
    fs::write(
        dir.path("module/test.2.tee"),
        "// function fake() do end\nvalue = 2\nfunction welcome() do end\nfunction hello() do end",
    )
    .unwrap();
    let path = dir.path("main.tee");
    let mut e = Editor::new(ScriptFile::open(path).unwrap(), Mode::Standard);
    paste(&mut e, "// import missing as test\nimport module.test.1 as prev\nimport module.test /* latest */ as test\nPRINT(test::");
    key(&mut e, KeyCode::Tab);
    assert_eq!(e.completion.as_ref().unwrap().choices, ["hello", "welcome"]);
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::Enter);
    assert!(e.buffer.text().ends_with("PRINT(test::welcome"));
    paste(&mut e, "(), prev::");
    key(&mut e, KeyCode::Tab);
    assert_eq!(e.completion.as_ref().unwrap().choices, ["old"]);
    key(&mut e, KeyCode::Enter);
    assert!(e.buffer.text().ends_with("prev::old"));
    paste(&mut e, "(), test::heBAD())");
    let caret = e.buffer.text().find("BAD").unwrap();
    e.buffer.go(caret, false);
    key(&mut e, KeyCode::Tab);
    assert!(e.buffer.text().ends_with("test::hello())"));
    ctrl(&mut e, 'z');
    assert!(e.buffer.text().ends_with("test::heBAD())"));
}

#[test]
fn ctrl_click_follows_a_wrapped_call_in_the_clicked_split_in_both_modes() {
    let text =
        "return \"한\" .. greet(1)\n// function greet()\nfunction greet(n) do\nreturn n\nend";
    for mode in [Mode::Standard, Mode::ViNormal] {
        let mut e = editor_for(Some("sample.tee"), text, mode);
        e.show_line_numbers = false;
        e.wrap_source = true;
        ctrl(&mut e, '4');
        let mut view = View::default();
        let size = (33, 12);
        let before = rendered(&mut view, &mut e, size, false);
        assert_eq!(before.cell(1, 1).unwrap().contents(), "e");
        ctrl_click(&mut view, &mut e, size, 1, 1);
        assert_eq!(e.buffer.split_side(), Some(Side::Left));
        assert_eq!(e.buffer.view_on(Side::Right).cursor(), 0);
        assert_eq!((e.buffer.row(), e.buffer.column()), (2, 9));
        let after = rendered(&mut view, &mut e, size, false);
        let (y, x) = after.cursor_position();
        assert_eq!(after.contents_between(y, x, y, x + 5), "greet");
        assert!(after.cell(y, x + 1).unwrap().inverse());
        assert!(e.buffer.selection().is_none() && !e.dirty());
        assert!(e.take_system_copy().is_none());
    }
}

fn ctrl_click(view: &mut View, e: &mut Editor, size: (u16, u16), column: u16, row: u16) {
    click_with(view, e, size, column, row, KeyModifiers::CONTROL);
}

fn click_with(
    view: &mut View,
    e: &mut Editor,
    size: (u16, u16),
    column: u16,
    row: u16,
    modifiers: KeyModifiers,
) -> Update {
    let down = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers,
    };
    view.handle(e, Event::Mouse(down), size);
    // The user may release the modifier before the mouse button.
    view.handle(
        e,
        mouse(MouseEventKind::Up(MouseButton::Left), column, row),
        size,
    )
}

#[test]
fn double_click_selects_only_the_function_name_and_alt_click_follows_it() {
    for mode in [Mode::Standard, Mode::ViNormal] {
        let mut e = editor_for(Some("main.tee"), "inc()\nfunction inc() do end", mode);
        let mut view = View::default();
        let size = (60, 12);
        click_with(&mut view, &mut e, size, 4, 0, KeyModifiers::NONE);
        assert_eq!((e.buffer.row(), e.buffer.column()), (0, 1));
        click_with(&mut view, &mut e, size, 4, 0, KeyModifiers::NONE);
        assert_eq!(e.buffer.selection(), Some(0..3));
        assert!(e.take_system_copy().is_none());
        ctrl(&mut e, 'c');
        assert_eq!(e.take_system_copy().as_deref(), Some("inc"));
        click_with(&mut view, &mut e, size, 4, 0, KeyModifiers::ALT);
        assert_eq!((e.buffer.row(), e.buffer.column()), (1, 9));
        assert!(e.take_system_copy().is_none());
    }
}

#[test]
fn double_click_places_the_caret_on_the_last_letter_before_moving_right() {
    let size = (40, 8);
    for mode in [Mode::Standard, Mode::ViNormal, Mode::ViInsert] {
        for text in ["alpha next", "alpha(value)"] {
            let mut e = editor_for(Some("main.tee"), text, mode);
            e.show_line_numbers = false;
            let mut view = View::default();
            for _ in 0..2 {
                click_with(&mut view, &mut e, size, 2, 0, KeyModifiers::NONE);
            }
            assert_eq!(e.buffer.selection(), Some(0..5));
            assert_eq!(e.buffer.cursor(), 4);
            let screen = rendered(&mut view, &mut e, size, true);
            for col in 0..=5 {
                assert_eq!(screen.cell(0, col).unwrap().inverse(), col < 5);
            }
            assert_eq!(screen.cursor_position(), (0, 4));
            assert!(!screen.hide_cursor());
            ctrl(&mut e, 'c');
            assert_eq!(e.take_system_copy().as_deref(), Some("alpha"));
            assert_eq!(e.buffer.cursor(), 4);
            key(&mut e, KeyCode::Right);
            assert!(e.buffer.selection().is_none());
            assert_eq!(e.buffer.cursor(), 5);
            assert_eq!(
                rendered(&mut view, &mut e, size, true).cursor_position(),
                (0, 5)
            );
        }
    }
}

#[test]
fn double_click_includes_the_last_grapheme_when_replacing_a_word() {
    let size = (40, 8);
    for (word, last) in [("x", 0), ("a한", 1), ("한e\u{301}", 2)] {
        let mut e = editor(&format!("{word}()"), Mode::Standard);
        let mut view = View::default();
        for _ in 0..2 {
            click_with(&mut view, &mut e, size, 3, 0, KeyModifiers::NONE);
        }
        assert_eq!(e.buffer.column(), last);
        assert_eq!(e.buffer.selection(), Some(0..word.len()));
        typed(&mut e, "z");
        assert_eq!(e.buffer.text(), "z()");
    }
}

#[test]
fn shift_arrows_extend_and_shrink_a_double_clicked_word_from_its_end() {
    let mut e = editor("한글()", Mode::Standard);
    let mut view = View::default();
    for (key, expected) in [(KeyCode::Right, "한글("), (KeyCode::Left, "한")] {
        for _ in 0..2 {
            click_with(&mut view, &mut e, (40, 8), 3, 0, KeyModifiers::NONE);
        }
        modified(&mut e, key, KeyModifiers::SHIFT);
        assert_eq!(&e.buffer.text()[e.buffer.selection().unwrap()], expected);
    }
}

#[test]
fn double_click_excludes_symbols_and_keeps_identifier_characters() {
    let text = r#"mod::get_value2(x.y+42,"a-b")"#;
    let mut e = editor_for(Some("main.tee"), text, Mode::Standard);
    e.show_line_numbers = false;
    let mut view = View::default();
    for (column, ch) in text.char_indices() {
        let expected = match column {
            0..=2 => Some("mod"),
            5..=14 => Some("get_value2"),
            16 => Some("x"),
            18 => Some("y"),
            20..=21 => Some("42"),
            24 => Some("a"),
            26 => Some("b"),
            _ => None,
        };
        for _ in 0..2 {
            click_with(
                &mut view,
                &mut e,
                (60, 12),
                column as u16,
                0,
                KeyModifiers::NONE,
            );
        }
        let selected = e.buffer.selection().map(|r| &e.buffer.text()[r]);
        assert_eq!(selected, expected, "double-clicked {ch} at column {column}");
        assert!(e.take_system_copy().is_none());
    }
}

#[test]
fn double_click_selects_a_word_across_wraps_and_wide_cells() {
    let word = "한e\u{301}_abc123_끝";
    let text = format!("a\t{word}\u{3000}end\r\nlast");
    let mut e = editor(&text, Mode::Standard);
    let mut view = View::default();
    let size = (16, 10);
    e.wrap_source = true;
    // The right half of 한 and the continuation select the same word.
    for (column, row, expected) in [(8, 0, word), (4, 1, word), (6, 2, "last")] {
        for _ in 0..2 {
            click_with(&mut view, &mut e, size, column, row, KeyModifiers::NONE);
        }
        assert_eq!(&e.buffer.text()[e.buffer.selection().unwrap()], expected);
        assert!(e.take_system_copy().is_none());
    }
}

#[test]
fn double_click_on_whitespace_gutter_or_padding_does_not_select_nearby_text() {
    let mut e = editor("one two\tthree\nshort", Mode::ViNormal);
    let mut view = View::default();
    let size = (40, 10);
    for (column, row) in [(6, 0), (10, 0), (1, 0), (25, 1), (3, 2)] {
        for _ in 0..2 {
            click_with(&mut view, &mut e, size, column, row, KeyModifiers::NONE);
        }
        assert!(e.buffer.selection().is_none());
        assert!(e.take_system_copy().is_none());
    }
}

#[test]
fn selecting_with_the_mouse_preserves_the_previous_copy_for_paste() {
    let mut e = editor("old new", Mode::Standard);
    let mut view = View::default();
    let size = (40, 10);
    e.select_source(0, 3);
    ctrl(&mut e, 'c');
    assert_eq!(e.take_system_copy().as_deref(), Some("old"));
    view.handle(
        &mut e,
        mouse(MouseEventKind::Down(MouseButton::Left), 7, 0),
        size,
    );
    view.handle(
        &mut e,
        mouse(MouseEventKind::Up(MouseButton::Left), 10, 0),
        size,
    );
    assert_eq!(e.buffer.selection(), Some(4..7));
    assert!(e.take_system_copy().is_none());
    ctrl(&mut e, 'v'); // With no desktop clipboard, paste the internal register.
    assert_eq!(e.buffer.text(), "old old");
}

#[test]
fn a_drag_or_wheel_between_clicks_cancels_double_click_selection() {
    let mut e = editor_for(
        Some("file.tee"),
        "inc()\nfunction inc() do end",
        Mode::Standard,
    );
    let mut view = View::default();
    let size = (60, 12);
    let click = |view: &mut View, e: &mut Editor| {
        click_with(view, e, size, 3, 0, KeyModifiers::NONE);
        assert_eq!(e.buffer.row(), 0);
        assert!(e.buffer.selection().is_none());
        assert!(e.found.is_none());
    };
    click(&mut view, &mut e);
    view.handle(&mut e, mouse(MouseEventKind::ScrollDown, 3, 0), size);
    click(&mut view, &mut e);
    for (kind, col) in [
        (MouseEventKind::Down(MouseButton::Left), 3),
        (MouseEventKind::Drag(MouseButton::Left), 6),
        (MouseEventKind::Up(MouseButton::Left), 6),
    ] {
        view.handle(&mut e, mouse(kind, col, 0), size);
    }
    assert_eq!(e.buffer.selection(), Some(0..3));
    assert!(e.take_system_copy().is_none());
    click(&mut view, &mut e);
}

#[test]
fn double_click_and_alt_click_open_output_paths_without_control() {
    let dir = Scratch::new();
    let entry = dir.path("run.tee");
    let report = dir.path("report.json");
    fs::write(&report, "{}").unwrap();
    fs::write(
        &entry,
        "PRINT(\"/tmp/picture.png\")\nPRINT(\"report.json\")",
    )
    .unwrap();
    for modifier in [KeyModifiers::NONE, KeyModifiers::ALT] {
        let mut e = Editor::from_paths(Mode::Standard, vec![entry.clone()]).unwrap();
        key(&mut e, KeyCode::F(7));
        wait_execution(&mut e, |run| !run.active());
        let mut view = View::default();
        let size = (80, 24);
        rendered(&mut view, &mut e, size, false);
        for row in [12, 13] {
            if modifier.is_empty() {
                assert!(matches!(
                    click_with(&mut view, &mut e, size, 3, row, modifier),
                    Update::Redraw
                ));
                assert_eq!(e.tabs().len(), 1);
            }
            let update = click_with(&mut view, &mut e, size, 3, row, modifier);
            if row == 12 {
                assert!(
                    matches!(update, Update::OpenImage(path) if path == Path::new("/tmp/picture.png"))
                );
            } else {
                assert_eq!(e.file.path.as_ref(), Some(&report));
            }
        }
    }
}

#[test]
fn ctrl_click_resolves_import_versions_and_uses_unsaved_module_definitions() {
    let dir = Scratch::new();
    fs::create_dir(dir.path("lib")).unwrap();
    let entry = dir.path("main.tee");
    let old = dir.path("lib/math.1.tee");
    let latest = dir.path("lib/math.2.tee");
    fs::write(&old, "function inc(n) do return n end").unwrap();
    fs::write(&latest, "// newest\nfunction inc(n) do return n + 1 end").unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![entry]).unwrap();
    paste(&mut e, "import lib.math.1 as old\nimport lib.math as m\nold::inc(1)\nm::inc(2)\nfunction inc() do end");
    let mut view = View::default();
    let size = (80, 15);
    ctrl_click(&mut view, &mut e, size, 9, 2);
    assert_eq!(e.file.path, Some(path_key(&old)));
    assert_eq!((e.buffer.row(), e.buffer.column()), (0, 9));
    e.select_tab(0);
    // The new tab bar shifts all text down by one row.
    ctrl_click(&mut view, &mut e, size, 7, 4);
    assert_eq!(e.file.path, Some(path_key(&latest)));
    assert_eq!((e.buffer.row(), e.buffer.column()), (1, 9));
    key(&mut e, KeyCode::Home);
    paste(&mut e, "// moved locally\n");
    e.select_tab(0);
    ctrl_click(&mut view, &mut e, size, 6, 4);
    assert_eq!((e.tabs().len(), e.active_tab()), (3, 2));
    assert_eq!((e.buffer.row(), e.buffer.column()), (2, 9));
    assert!(e.tabs()[0].dirty() && e.dirty());
    assert!(!fs::read_to_string(latest)
        .unwrap()
        .contains("moved locally"));
}

#[test]
fn ctrl_click_skips_non_calls_and_does_not_open_unresolved_targets() {
    let dir = Scratch::new();
    fs::write(dir.path("math.tee"), "function other() do end").unwrap();
    let text = "import math as m\n// inc()\n\"inc()\"\ninc = 1\nPRINT(inc)\nm::inc()\nmissing::inc()\ninc()\nfunction inc() do end";
    let mut e = Editor::from_paths(Mode::Standard, vec![dir.path("main.tee")]).unwrap();
    paste(&mut e, text);
    let mut view = View::default();
    let size = (70, 16);
    for (x, y) in [(6, 1), (4, 2), (3, 3), (4, 4), (1, 7)] {
        ctrl_click(&mut view, &mut e, size, x, y);
        assert_eq!(e.buffer.row(), y as usize);
        assert!(e.found.is_none() && e.message.is_empty());
    }
    ctrl_click(&mut view, &mut e, size, 7, 5);
    assert!(e.message.contains("not found"));
    ctrl_click(&mut view, &mut e, size, 13, 6);
    assert!(e.message.contains("missing"));
    assert_eq!(e.tabs().len(), 1);
    let down = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 3,
        row: 7,
        modifiers: KeyModifiers::CONTROL,
    };
    view.handle(&mut e, Event::Mouse(down), size);
    view.handle(
        &mut e,
        mouse(MouseEventKind::Up(MouseButton::Left), 6, 7),
        size,
    );
    assert!(e.take_system_copy().is_none());
    ctrl(&mut e, 'c');
    assert_eq!(e.take_system_copy().as_deref(), Some("inc"));
    assert_eq!(e.buffer.row(), 7);
}

#[test]
fn module_completion_hides_leading_underscores_even_after_typing_one() {
    let dir = Scratch::new();
    fs::write(
        dir.path("math.tee"),
        "function _helper(n) do return n end\nfunction add_one(n) do return n + 1 end",
    )
    .unwrap();
    let mut e = Editor::new(
        ScriptFile::open(dir.path("main.tee")).unwrap(),
        Mode::Standard,
    );
    paste(&mut e, "import math as m\nm::");
    key(&mut e, KeyCode::Tab);
    assert_eq!(e.completion.as_ref().unwrap().choices, ["add_one"]);
    key(&mut e, KeyCode::Esc);
    typed(&mut e, "_");
    key(&mut e, KeyCode::Tab);
    assert!(e.completion.is_none());
    assert!(e.buffer.text().ends_with("m::_"));
    typed(&mut e, "helper(");
    assert_eq!(e.signature.as_ref().unwrap().label, "m::_helper(n)");
}

#[test]
fn module_completion_ignores_builtins_comments_and_strings() {
    let dir = Scratch::new();
    let path = dir.path("main.tee");
    for end in ["missing::PRI", "a::PRI", "// a::", "\"a::"] {
        let text = format!("import absent as a\n{end}");
        let completion = Syntax::new(&text).complete(&text, text.len(), Some(&path));
        assert!(completion.is_none_or(|c| c.choices.is_empty()));
    }
    let text = "import absent as a\n::PRI";
    let c = Syntax::new(text)
        .complete(text, text.len(), Some(&path))
        .unwrap();
    assert_eq!(c.choices, ["PRINT", "PRINTF"]);
}

#[test]
fn parameter_hints_track_nested_calls_quoted_commas_and_containers() {
    let mut e = editor_for(Some("script.tee"), "", Mode::Standard);
    let check = |e: &Editor, label: &str, current: &str| {
        let hint = e.signature.as_ref().unwrap();
        assert_eq!(hint.label, label);
        assert_eq!(&hint.label[hint.active.clone()], current);
    };
    typed(&mut e, "PRINTF(");
    check(&e, "PRINTF(format, values...)", "format");
    typed(&mut e, r#""a,b)", SUBSTRING("#);
    let substring = "SUBSTRING(s, start, [length])";
    check(&e, substring, "s");
    paste(&mut e, "\"한,글\", /* , ) */\n(1 + 2)");
    check(&e, substring, "start");
    typed(&mut e, ",");
    check(&e, substring, "[length]");
    key(&mut e, KeyCode::Left);
    check(&e, substring, "start");
    key(&mut e, KeyCode::Right);
    typed(&mut e, "3), 42,");
    check(&e, "PRINTF(format, values...)", "values...");
    typed(&mut e, "GET(");
    paste(&mut e, r#"{"a": [1, 2], "b": 3"#);
    check(&e, "GET(obj, key, ...)", "obj");
    typed(&mut e, "},");
    check(&e, "GET(obj, key, ...)", "key");
    typed(&mut e, r#""a"))"#);
    assert!(e.signature.is_none());
}

#[test]
fn parameter_hints_use_unsaved_declarations_and_resolved_module_parameters() {
    let dir = Scratch::new();
    fs::write(
        dir.path("math.2.tee"),
        "function add(left, right) do return left + right end",
    )
    .unwrap();
    let mut e = Editor::new(
        ScriptFile::open(dir.path("main.tee")).unwrap(),
        Mode::ViInsert,
    );
    paste(&mut e, "import math.2 as m\n\n// function add(fake) do end\nfunction add(a, /*,*/\n b) do return a+b end");
    let at = e.buffer.start(1);
    e.buffer.go(at, false);
    typed(&mut e, "add(");
    assert_eq!(e.signature.as_ref().unwrap().label, "add(a, b)");
    typed(&mut e, "m::");
    key(&mut e, KeyCode::Tab);
    key(&mut e, KeyCode::Enter);
    typed(&mut e, "(");
    assert_eq!(e.signature.as_ref().unwrap().label, "m::add(left, right)");
    fs::remove_file(dir.path("math.2.tee")).unwrap();
    typed(&mut e, "1,");
    let hint = e.signature.as_ref().unwrap();
    assert_eq!(&hint.label[hint.active.clone()], "right");
    typed(&mut e, "2),");
    let hint = e.signature.as_ref().unwrap();
    assert_eq!(&hint.label[hint.active.clone()], "b");
    key(&mut e, KeyCode::Esc);
    assert!(e.signature.is_none());
    assert!(matches!(e.mode, Mode::ViNormal));
}

#[test]
fn matching_brackets_skip_strings_and_comments_in_both_directions() {
    let text = r#"f({"items": ["한글 \")]}", // )]}
    g(1), /* ({[ */ "([{"
]})"#;
    let mut e = editor_for(Some("nested.tee"), text, Mode::Standard);
    let inner = text.find("(1)").unwrap();
    let pairs = [
        (1, text.len() - 1),
        (text.find('{').unwrap(), text.len() - 2),
        (text.find('[').unwrap(), text.len() - 3),
        (inner, inner + 2),
    ];
    for (at, _) in text.match_indices(['(', ')', '[', ']', '{', '}']) {
        e.buffer.go(at, false);
        let expected = pairs.iter().find_map(|&(a, b)| {
            if a == at {
                Some(b)
            } else if b == at {
                Some(a)
            } else {
                None
            }
        });
        assert_eq!(
            matching_bracket(&e.buffer, e.syntax.as_ref()),
            expected,
            "at {at}"
        );
    }
    for text in [
        "(1",
        ")",
        "(()",
        "( /* )",
        "( \"unfinished )",
        "[[1]",
        "{ /* }",
        "[}",
    ] {
        let e = editor_for(Some("partial.tee"), text, Mode::Standard);
        assert_eq!(
            matching_bracket(&e.buffer, e.syntax.as_ref()),
            None,
            "{text}"
        );
    }
}

#[test]
fn nested_arrays_and_objects_highlight_only_the_matching_bracket() {
    let text = r#"[{"a":[]}]"#;
    for (file, mode) in [(Some("data.json"), Mode::Standard), (None, Mode::ViNormal)] {
        let mut e = editor_for(file, text, mode);
        e.show_line_numbers = false;
        let mut view = View::default();
        for (left, right) in [(0, 9), (1, 8), (6, 7)] {
            for (at, mate) in [(left, right), (right, left)] {
                e.buffer.go(at, false);
                let screen = rendered(&mut view, &mut e, (30, 6), true);
                for col in 0..text.len() {
                    let cell = screen.cell(0, col as u16).unwrap();
                    assert_eq!(cell.underline(), col == mate, "cursor {at}, column {col}");
                    assert_eq!(cell.bold(), col == mate);
                }
            }
        }
    }
}

#[test]
fn crossed_brackets_have_no_match_in_either_direction() {
    for file in [Some("bad.tee"), None] {
        let mut e = editor_for(file, "([)]", Mode::Standard);
        for at in 0..4 {
            e.buffer.go(at, false);
            assert_eq!(matching_bracket(&e.buffer, e.syntax.as_ref()), None);
        }
    }
}

#[test]
fn matching_parenthesis_follows_the_caret_without_coloring_adjacent_text() {
    let mut e = editor_for(Some("calls.tee"), "(1)+(2)", Mode::Standard);
    let mut view = View::default();
    let size = (30, 6);
    e.show_line_numbers = false;
    let screen = rendered(&mut view, &mut e, size, true);
    assert_eq!(screen.cursor_position(), (0, 0));
    let mate = screen.cell(0, 2).unwrap();
    let background = if crossterm::style::Colored::ansi_color_disabled() {
        vt100::Color::Default
    } else {
        vt100::Color::Idx(11)
    };
    assert_eq!(mate.bgcolor(), background);
    assert!(mate.underline() && mate.bold());
    assert_eq!(screen.cell(0, 3).unwrap().bgcolor(), vt100::Color::Default);
    key(&mut e, KeyCode::Right);
    let screen = rendered(&mut view, &mut e, size, true);
    assert!(!screen.cell(0, 2).unwrap().underline());
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        view.handle(&mut e, mouse(kind, 6, 0), size);
    }
    let screen = rendered(&mut view, &mut e, size, true);
    assert_eq!(screen.cursor_position(), (0, 6));
    for x in 0..7 {
        assert_eq!(screen.cell(0, x).unwrap().underline(), x == 4);
    }
    key(&mut e, KeyCode::Delete);
    assert!(!rendered(&mut view, &mut e, size, true)
        .cell(0, 4)
        .unwrap()
        .underline());
    ctrl(&mut e, 'z');
    assert!(rendered(&mut view, &mut e, size, true)
        .cell(0, 4)
        .unwrap()
        .underline());
}

#[test]
fn matching_parentheses_follow_soft_wraps_in_vi_without_syntax_colors() {
    let mut e = editor("(한글123456789)x", Mode::ViNormal);
    e.show_line_numbers = false;
    e.wrap_source = true;
    let mut view = View::default();
    let size = (12, 6);
    let screen = rendered(&mut view, &mut e, size, true);
    let mate = screen.cell(1, 2).unwrap();
    assert_eq!(mate.contents(), ")");
    assert!(mate.underline() && mate.bold());
    assert_eq!(mate.bgcolor(), vt100::Color::Default);
    assert_eq!(mate.fgcolor(), screen.cell(1, 1).unwrap().fgcolor());
    typed(&mut e, "$h");
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.cursor_position(), (1, 2));
    assert!(screen.cell(0, 0).unwrap().underline());
    assert!(!screen.cell(1, 2).unwrap().underline());
}

#[test]
fn matching_parentheses_stay_in_the_active_document_across_splits() {
    let dir = Scratch::new();
    let paths = ["first.tee", "second.json"].map(|name| dir.path(name));
    for path in &paths {
        fs::write(path, format!("({})", "\n".repeat(20))).unwrap();
    }
    let mut e = Editor::from_paths(Mode::Standard, paths.to_vec()).unwrap();
    e.show_line_numbers = false;
    e.split_open_files();
    let mut view = View::default();
    let size = (41, 8);
    ctrl(&mut e, 'l');
    ctrl(&mut e, 'p');
    ctrl(&mut e, '4');
    modified(&mut e, KeyCode::End, KeyModifiers::CONTROL);
    key(&mut e, KeyCode::Left);
    let screen = rendered(&mut view, &mut e, size, false);
    assert!(screen.cell(1, 0).unwrap().underline());
    ctrl(&mut e, 'p');
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.cell(1, 0).unwrap().contents(), "(");
    assert!(!screen.cell(1, 0).unwrap().underline());
}

#[test]
fn parameter_hints_ignore_non_calls_and_can_be_dismissed_without_editing() {
    for text in [
        "// PRINT(",
        "/* PRINT(",
        "\"PRINT(",
        "function PRINT(",
        "unknown(",
        "missing::PRINT(",
    ] {
        let mut e = editor_for(Some("script.tee"), "", Mode::Standard);
        typed(&mut e, text);
        assert!(e.signature.is_none(), "{text}");
    }
    let mut plain = editor_for(Some("notes.txt"), "", Mode::Standard);
    typed(&mut plain, "PRINT(");
    assert!(plain.signature.is_none());
    let mut e = editor_for(Some("script.tee"), "", Mode::Standard);
    typed(&mut e, "DATE(");
    assert_eq!(e.signature.as_ref().unwrap().label, "DATE()");
    key(&mut e, KeyCode::Esc);
    assert!(e.signature.is_none());
    assert_eq!(e.buffer.text(), "DATE(");
}

#[test]
fn parameter_popup_highlights_the_argument_and_fits_a_narrow_split() {
    let mut e = editor_for(Some("script.tee"), "", Mode::Standard);
    typed(&mut e, "SUBSTRING(\"x\",");
    let mut view = View::default();
    let screen = rendered(&mut view, &mut e, (70, 10), true);
    let row = screen.contents_between(1, 0, 1, 70);
    assert!(row.contains("SUBSTRING(s, start, [length])"), "{row}");
    let x = row.find("start").unwrap() as u16;
    assert!(screen.cell(1, x).unwrap().inverse());
    assert!(!screen.cell(1, x - 1).unwrap().inverse());
    assert_eq!(screen.cursor_position(), (0, 17));
    ctrl(&mut e, '\\');
    typed(&mut e, "PROGRESS(");
    let screen = rendered(&mut view, &mut e, (22, 8), false);
    assert!(screen
        .contents_between(7, 0, 7, 22)
        .contains("PROGRESS(value)"));
    assert_eq!(screen.contents_between(1, 10, 1, 11), "│");
}

#[test]
fn accepting_completion_replaces_the_whole_token_and_undo_restores_it() {
    let mut e = editor_for(Some("item.tee"), "PRIold()", Mode::Standard);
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
    b.undo(1);
    assert_eq!(b.text(), s);
    let mut invalid = Buffer::new("PRINT(\"unfinished".into());
    assert!(format_buffer(&mut invalid)
        .unwrap_err()
        .contains("line 1, column 7"));
    assert_eq!(invalid.revision, 0);
}

#[test]
fn propertee_server_edits_preserve_statement_boundaries() {
    use crate::language::apply_propertee_format;
    for (original, edit) in [("return\n42", "return 42"), ("return 42", "return\r\n42")] {
        let mut b = Buffer::new(original.into());
        assert!(apply_propertee_format(&mut b, edit).is_err());
        assert_eq!(b.text(), original);
        assert_eq!(b.revision, 0);
    }
    let mut b = Buffer::new("\r\nx=1\r\n\r\n\r\nreturn x\r\n".into());
    assert_eq!(
        apply_propertee_format(&mut b, "x = 1\r\n\r\nreturn x\r\n"),
        Ok(true)
    );
}

#[test]
fn json_formatting_puts_each_entry_on_its_own_line_without_rewriting_values() {
    let source = r#"{"z":[1.20e-03,{"a":"한, \":{}[]\u0020","a":null},true],"b": [ ],"c":{ }}"#;
    let expected = r#"{
    "z": [
        1.20e-03,
        {
            "a": "한, \":{}[]\u0020",
            "a": null
        },
        true
    ],
    "b": [],
    "c": {}
}"#;
    let mut e = editor_for(Some("config.JsOn"), source, Mode::Standard);
    let at = source.find('한').unwrap();
    e.buffer.go(at, false);
    key(&mut e, KeyCode::F(4));
    assert_eq!(e.buffer.text(), expected);
    assert_eq!(e.buffer.cursor(), expected.find('한').unwrap());
    key(&mut e, KeyCode::F(4));
    assert_eq!(e.message, "Already formatted");
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), source);
    assert_eq!(e.buffer.cursor(), at);
}

#[test]
fn vi_format_expands_json_arrays_and_preserves_crlf_and_script_layout() {
    let source = "[1,2,[3]]\r\n";
    for (file, expected) in [
        (
            "items.json",
            "[\r\n    1,\r\n    2,\r\n    [\r\n        3\r\n    ]\r\n]\r\n",
        ),
        ("items.tee", "[1, 2, [3]]\r\n"),
    ] {
        let mut e = editor_for(Some(file), source, Mode::ViNormal);
        typed(&mut e, ":format");
        key(&mut e, KeyCode::Enter);
        assert_eq!(e.buffer.text(), expected);
    }
}

#[test]
fn invalid_json_is_left_untouched_when_formatting() {
    let source = r#"{"items":[1,2,]}"#;
    let mut e = editor_for(Some("items.json"), source, Mode::Standard);
    key(&mut e, KeyCode::F(4));
    assert!(e.message.contains("Invalid JSON"), "{}", e.message);
    assert_eq!(e.buffer.text(), source);
    assert_eq!(e.buffer.revision, 0);
}

#[test]
fn formatting_preserves_multiline_tokens_and_aligns_continuations_and_comments() {
    let source =
        "x=\n MAP(\n a,- n\n)\nliteral= \"한\r\n   \\\"끝\"\n/* raw\n  z */\nz=1        // hi\t\n";
    let expected = "x =\n    MAP(\n        a, -n\n    )\nliteral = \"한\r\n   \\\"끝\"\n/* raw\n  z */\nz = 1      // hi\n";
    let mut b = Buffer::new(source.into());
    assert_eq!(format_buffer(&mut b), Ok(true));
    assert_eq!(b.text(), expected);
    assert_eq!(format_buffer(&mut b), Ok(false));

    let mut open_comment = Buffer::new("x=1\r\n  /* still editing".into());
    assert!(format_buffer(&mut open_comment)
        .unwrap_err()
        .contains("line 2, column 3"));
    assert_eq!(open_comment.revision, 0);
}

#[test]
fn formatting_monitor_and_member_access_keeps_the_same_parse() {
    let source =
        "  multi do\r\n  a=[\r\n - 1,[2..4]\r\n  ]\r\n monitor 10\r\n  ::x=f ( a.$k )\r\nend\r\n";
    let expected = "multi do\r\n    a = [\r\n        -1, [2..4]\r\n    ]\r\nmonitor 10\r\n    ::x = f(a.$k)\r\nend\r\n";
    let tree = |s: &str| {
        let program = propertee_core::parser::parse(s, "<memory>").unwrap();
        propertee_core::parser::dump::to_string_tree(&program)
    };
    let before = tree(source);
    let mut b = Buffer::new(source.into());
    assert_eq!(format_buffer(&mut b), Ok(true));
    assert_eq!(b.text(), expected);
    assert_eq!(tree(b.text()), before);
}

#[test]
fn format_and_check_follow_the_runtimes_handler_rules() {
    let source = "onerror error do\nPRINT(error.message)\nend\nfunction on() do\nonstop stop do\nreturn stop.message\nend\nend\non ()";
    let expected = "onerror error do\n    PRINT(error.message)\nend\nfunction on() do\n    onstop stop do\n        return stop.message\n    end\nend\non()";
    let mut e = editor_for(Some("handler.tee"), source, Mode::Standard);
    key(&mut e, KeyCode::F(4));
    assert_eq!(e.buffer.text(), expected);
    ctrl(&mut e, 'k');
    assert_eq!(e.message, "Syntax OK");

    for old in ["on error do\nend", "function f() do\non stop do\nend\nend"] {
        let mut e = editor_for(Some("handler.tee"), old, Mode::Standard);
        ctrl(&mut e, 'k');
        assert!(e.message.starts_with("syntax error at "), "{}", e.message);
    }
    for (source, handler, reason) in [
        ("x=1\nonerror do\nend", "onerror", "right after the imports"),
        (
            "function f() do\r    onstop do\r    end\r    return 0\rend",
            "onstop",
            "at the end of a function",
        ),
    ] {
        let mut e = editor_for(Some("handler.tee"), source, Mode::Standard);
        ctrl(&mut e, 'k');
        assert!(e.message.contains(reason), "{}", e.message);
        assert_eq!(e.buffer.cursor(), source.find(handler).unwrap());
    }
}

#[test]
fn syntax_check_uses_unsaved_text_without_running_or_saving_it() {
    let dir = Scratch::new();
    let file = dir.path("script.tee");
    let marker = dir.path("ran");
    fs::write(&file, "x = )").unwrap();
    let mut e = Editor::new(ScriptFile::open(file.clone()).unwrap(), Mode::Standard);
    ctrl(&mut e, 'a');
    paste(
        &mut e,
        &format!(
            "WRITE_FILE(\"{}\", \"ran\")\nFAIL(\"runtime\")",
            marker.to_string_lossy().replace('\\', "\\\\")
        ),
    );
    ctrl(&mut e, 'a');
    let selection = e.buffer.selection();
    let revision = e.buffer.revision;
    ctrl(&mut e, 'k');
    assert_eq!(e.message, "Syntax OK");
    assert_eq!(e.buffer.selection(), selection);
    assert_eq!(e.buffer.revision, revision);
    assert!(matches!(e.panel, Panel::Editing));
    assert!(!marker.exists());
    assert_eq!(fs::read_to_string(&file).unwrap(), "x = )");

    paste(&mut e, "import absent as m\nreturn m::f()");
    assert!(e.message.is_empty());
    ctrl(&mut e, 'k');
    assert!(
        e.message.contains("Module 'absent' was not found"),
        "{}",
        e.message
    );
    assert_eq!(e.buffer.cursor(), 0);
    assert_eq!(fs::read_to_string(file).unwrap(), "x = )");
}

#[test]
fn cancelling_plain_text_tool_prompts_preserves_selection_and_plain_editing() {
    for name in [
        None,
        Some("README"),
        Some("notes.txt"),
        Some("backup.tee.bak"),
        Some("a.jsonl"),
        Some("task.sh.bak"),
        Some("task.csh.bak"),
    ] {
        let mut e = editor_for(name, "if true then\r\nPRI", Mode::Standard);
        assert!(e.syntax.is_none());

        ctrl(&mut e, 'a');
        let selection = e.buffer.selection();
        ctrl(&mut e, 'k');
        assert!(matches!(e.panel, Panel::FileMenu(_)));
        assert!(e.message.is_empty());
        key(&mut e, KeyCode::Esc);
        key(&mut e, KeyCode::F(4));
        assert!(matches!(e.panel, Panel::FileMenu(_)));
        paste(&mut e, "ignored");
        key(&mut e, KeyCode::Esc);
        assert_eq!(e.buffer.selection(), selection);
        assert_eq!(e.language(), Language::Plain);
        assert_eq!(e.buffer.revision, 0);
        assert_eq!(e.buffer.text(), "if true then\r\nPRI");

        modified(&mut e, KeyCode::End, KeyModifiers::CONTROL);
        key(&mut e, KeyCode::Tab);
        assert!(e.completion.is_none());
        assert_eq!(e.buffer.line(1), "PRI ");
        modified(&mut e, KeyCode::Home, KeyModifiers::CONTROL);
        key(&mut e, KeyCode::End);
        key(&mut e, KeyCode::Enter);
        assert_eq!(e.buffer.text(), "if true then\r\n\r\nPRI ");
    }
}

#[test]
fn selecting_a_type_resumes_only_the_requested_tool_and_leaves_the_tab_untitled() {
    let mut e = editor("x=)", Mode::Standard);
    ctrl(&mut e, 'k');
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.language(), Language::ProperTee);
    assert!(
        e.message.starts_with("syntax error at 1:3"),
        "{}",
        e.message
    );
    assert_eq!(e.buffer.cursor(), 2);
    assert!(!e.dirty());
    assert!(e.file.path.is_none());

    ctrl(&mut e, 'n');
    assert_eq!(e.language(), Language::Plain);
    paste(&mut e, "[1,2]");
    key(&mut e, KeyCode::F(4));
    typed(&mut e, "2");
    assert_eq!(e.language(), Language::Json);
    assert_eq!(e.buffer.text(), "[\n    1,\n    2\n]");
    assert_eq!(e.message, "Formatted");
    assert!(e.file.path.is_none());
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), "[1,2]");
    assert_eq!(e.language(), Language::Json);
    key(&mut e, KeyCode::F(4));
    assert_eq!(e.message, "Formatted");
    e.select_tab(0);
    assert_eq!(e.language(), Language::ProperTee);
    assert_eq!(e.buffer.text(), "x=)");
}

#[test]
fn alt_l_does_not_open_the_file_type_menu_or_edit_text() {
    for mode in [Mode::Standard, Mode::ViNormal, Mode::ViInsert] {
        let mut e = editor("sample", mode);
        modified(&mut e, KeyCode::Char('l'), KeyModifiers::ALT);
        assert!(matches!(e.panel, Panel::Editing));
        assert_eq!(e.buffer.text(), "sample");
        assert_eq!(e.buffer.cursor(), 0);
    }
}

#[test]
fn manual_type_survives_cancel_and_failed_save_then_follows_the_first_saved_name() {
    let dir = Scratch::new();
    let mut e = editor("[1,2]", Mode::Standard);
    e.request_file_action(crate::editor::FileAction::FileType);
    typed(&mut e, "2");
    assert!(!e.dirty());
    assert_eq!(e.buffer.revision, 0);
    ctrl(&mut e, 's');
    key(&mut e, KeyCode::Esc);
    assert_eq!(e.language(), Language::Json);
    let taken = dir.path("existing.tee");
    fs::write(&taken, "original").unwrap();
    ctrl(&mut e, 's');
    prompt_value(&mut e, &taken);
    assert_eq!(fs::read_to_string(taken).unwrap(), "original");
    assert!(e.file.path.is_none());
    assert_eq!(e.language(), Language::Json);
    ctrl(&mut e, 's');
    prompt_value(&mut e, &dir.path("notes.txt"));
    assert_eq!(e.language(), Language::Plain);
    assert!(e.syntax.is_none());
    key(&mut e, KeyCode::F(4));
    typed(&mut e, "1");
    assert_eq!(e.buffer.text(), "[1, 2]");
    ctrl(&mut e, 's');
    assert_eq!(e.language(), Language::ProperTee);
    e.request_file_action(crate::editor::FileAction::FileType);
    typed(&mut e, "0");
    assert_eq!(e.language(), Language::Plain);
}

#[test]
fn clicking_a_file_type_after_format_refreshes_highlighting_even_on_a_small_screen() {
    let mut e = editor("[1,2]", Mode::Standard);
    let mut view = View::default();
    let size = (36, 6);
    key(&mut e, KeyCode::F(4));
    let menu = rendered(&mut view, &mut e, size, false);
    let row = (0..size.1)
        .find(|&y| menu.contents_between(y, 0, y, size.0).contains("2  JSON"))
        .unwrap();
    view.handle(
        &mut e,
        mouse(MouseEventKind::Down(MouseButton::Left), 24, row),
        size,
    );
    assert!(matches!(e.panel, Panel::Editing));
    assert_eq!(e.language(), Language::Json);
    assert_eq!(e.buffer.text(), "[\n    1,\n    2\n]");
    assert_eq!(
        e.propertee().unwrap().tokens.last().unwrap().piece.end,
        e.buffer.text().len()
    );
}

#[test]
fn bash_uses_extensions_dotfiles_and_named_shebangs_only() {
    use crate::language::Language;
    for path in [
        "deploy.sh",
        "run.BaSH",
        "user/.bashrc",
        ".bash_profile",
        ".bash_aliases",
    ] {
        let e = editor_for(Some(path), "echo ok", Mode::Standard);
        assert_eq!(e.language(), Language::Bash, "{path}");
        assert!(e.syntax.is_some());
    }
    for line in [
        "#!/bin/bash",
        "#!/usr/bin/env bash",
        "#! /usr/bin/env -S bash -eux",
    ] {
        let mut e = editor_for(Some("deploy"), "", Mode::Standard);
        paste(&mut e, line);
        assert_eq!(e.language(), Language::Bash);
        assert!(e.syntax.is_some());
        ctrl(&mut e, 'a');
        paste(&mut e, "#!/bin/sh");
        assert_eq!(e.language(), Language::Plain);
        assert!(e.syntax.is_none());
        assert!(editor(line, Mode::Standard).syntax.is_none());
        assert!(editor_for(Some("notes.txt"), line, Mode::Standard)
            .syntax
            .is_none());
    }
}

#[test]
fn bash_save_as_enables_shell_comments_and_completions() {
    let dir = Scratch::new();
    let mut e = editor("", Mode::Standard);
    paste(&mut e, "MY_FOLDER=ok\necho \"$MY_F");
    ctrl(&mut e, 's');
    prompt_value(&mut e, &dir.path("example.sh"));
    key(&mut e, KeyCode::Tab);
    assert_eq!(e.buffer.line(1), "echo \"$MY_FOLDER");
    ctrl(&mut e, '/');
    assert_eq!(e.buffer.line(1), "# echo \"$MY_FOLDER");
    ctrl(&mut e, '/');
    paste(&mut e, "\"\nprin");
    key(&mut e, KeyCode::Tab);
    assert_eq!(e.buffer.line(2), "printf");
}

#[test]
fn tcsh_highlights_shell_words_and_expansions_without_losing_utf8_offsets() {
    use Color::{Blue, Cyan, DarkGrey, Green, Magenta, Reset, Yellow};
    let source = concat!(
        "#!/usr/bin/tcsh\r\nif ( $#argv > 0 && $?HOME ) then\r\n",
        "  setenv NAME \"한글 # ${HOME}/$argv[1]\" # 설명\n",
        "  echo '$literal # text' \\# \"\\$escaped\" /bin/echo $1 $$ $*\nendif",
    );
    for name in ["task.TsH", "task.tcsh", "task.CSH"] {
        let e = editor_for(Some(name), source, Mode::Standard);
        let tokens = e.syntax.as_ref().unwrap().tokens();
        let mut end = 0;
        let mut colors = Vec::new();
        for token in tokens {
            assert_eq!(token.piece.start, end);
            end = token.piece.end;
            assert!(end > token.piece.start);
            colors.push((token.piece.text(source), token.color));
        }
        assert_eq!(end, source.len());
        for expected in [
            ("#!/usr/bin/tcsh", DarkGrey),
            ("if", Magenta),
            ("$#argv", Blue),
            ("0", Yellow),
            ("$?HOME", Blue),
            ("then", Magenta),
            ("setenv", Cyan),
            ("\"한글 # ", Green),
            ("${HOME}", Blue),
            ("$argv", Blue),
            ("# 설명", DarkGrey),
            ("echo", Cyan),
            ("'$literal # text'", Green),
            ("\\#", Reset),
            ("\"\\$escaped\"", Green),
            ("/bin/echo", Reset),
            ("$1", Blue),
            ("$$", Blue),
            ("$*", Blue),
            ("endif", Magenta),
        ] {
            assert!(colors.contains(&expected), "{name}: missing {expected:?}");
        }
    }
}

#[test]
fn tcsh_edits_recover_from_open_quotes_and_skip_brackets_in_strings_and_comments() {
    let mut e = editor_for(Some("task.tsh"), "", Mode::Standard);
    let text = "echo \"$name\nforeach x ( ')' \\) # )\n)";
    paste(&mut e, text);
    let tokens = e.syntax.as_ref().unwrap().tokens();
    assert!(tokens
        .iter()
        .any(|t| t.piece.text(text) == "foreach" && t.color == Color::Magenta));
    e.buffer.go(text.find('(').unwrap(), false);
    assert_eq!(
        matching_bracket(&e.buffer, e.syntax.as_ref()),
        Some(text.len() - 1)
    );
    ctrl(&mut e, 'a');
    ctrl(&mut e, '/');
    assert_eq!(e.buffer.text(), format!("# {}", text.replace('\n', "\n# ")));
    assert_eq!(
        e.syntax.as_ref().unwrap().tokens()[0].color,
        Color::DarkGrey
    );
    ctrl(&mut e, '/');
    assert_eq!(e.buffer.text(), text);
}

#[test]
fn shell_tab_completes_builtins_and_declared_variables_but_skips_comments() {
    let mut e = editor_for(Some("demo.csh"), "", Mode::Standard);
    typed(&mut e, "seten");
    key(&mut e, KeyCode::Tab);
    assert_eq!(e.buffer.text(), "setenv");
    paste(&mut e, " MY_FOLDER demo\necho \"$MY_F");
    key(&mut e, KeyCode::Tab);
    assert_eq!(e.buffer.line(1), "echo \"$MY_FOLDER");
    paste(&mut e, "\" # seten");
    key(&mut e, KeyCode::Tab);
    assert!(e.buffer.line(1).trim_end().ends_with("# seten"));
}

#[test]
fn python_has_its_own_comments_and_launch_fields() {
    let mut e = editor_for(Some("example.PY"), "print(123)", Mode::Standard);
    assert!(e.propertee().is_none());
    assert!(e.syntax.is_some());
    ctrl(&mut e, '/');
    assert_eq!(e.buffer.text(), "# print(123)");
    ctrl(&mut e, '/');
    assert_eq!(e.buffer.text(), "print(123)");
    modified(&mut e, KeyCode::F(7), KeyModifiers::CONTROL);
    key(&mut e, KeyCode::Tab);
    let Panel::Arguments(prompt) = &e.panel else {
        panic!("missing argument prompt")
    };
    assert!(prompt.field == crate::editor::ArgumentField::Args);
    assert!(prompt.row_at(0, 10, 9).is_none());
    assert_eq!(prompt.history_label("--show-shell\t\t{}\tmy arg"), "my arg");
}

#[test]
fn tcsh_save_as_switches_highlighting_and_disables_propertee_tools() {
    let dir = Scratch::new();
    let mut e = editor_for(Some("script.tee"), "PRI", Mode::Standard);
    key(&mut e, KeyCode::F(6));
    prompt_value(&mut e, &dir.path("script.tcsh"));
    assert_eq!(e.language(), crate::language::Language::Tcsh);
    key(&mut e, KeyCode::F(4));
    assert_eq!(e.message, "Formatting is off for tcsh");
    assert_eq!(e.buffer.revision, 0);
    key(&mut e, KeyCode::End);
    key(&mut e, KeyCode::Tab);
    assert!(e.completion.is_none());
    assert_eq!(e.buffer.text(), "PRI ");
    typed(&mut e, "SUBSTRING(");
    assert!(e.signature.is_none());
    key(&mut e, KeyCode::F(6));
    prompt_value(&mut e, &dir.path("again.tee"));
    assert!(e.propertee().is_some());
}

#[test]
fn save_as_changes_syntax_only_after_a_successful_save() {
    let dir = Scratch::new();
    let mut e = Editor::new(ScriptFile::default(), Mode::Standard);
    paste(&mut e, "return 7");
    ctrl(&mut e, 's');
    prompt_value(&mut e, &dir.path("example.TEE"));
    ctrl(&mut e, 'k');
    assert_eq!(e.message, "Syntax OK");

    let existing = dir.path("occupied.txt");
    fs::write(&existing, "keep").unwrap();
    key(&mut e, KeyCode::F(6));
    prompt_value(&mut e, &existing);
    assert!(e.syntax.is_some());
    assert_eq!(fs::read_to_string(existing).unwrap(), "keep");

    key(&mut e, KeyCode::F(6));
    prompt_value(&mut e, &dir.path("example.txt"));
    assert!(e.syntax.is_none());
    assert_eq!(e.buffer.text(), "return 7");
    ctrl(&mut e, 'a');
    paste(&mut e, r#"{"key":true}"#);
    key(&mut e, KeyCode::F(6));
    prompt_value(&mut e, &dir.path("config.JsOn"));
    ctrl(&mut e, 'k');
    assert_eq!(e.message, "Syntax OK");
    ctrl(&mut e, 'n');
    assert!(e.syntax.is_none());
    e.select_tab(0);
    assert!(e.syntax.is_some());
}

#[test]
fn syntax_check_locates_the_first_error_and_rechecks_the_correction() {
    let text = "x=\"첫째\r둘째\"\r\n\tvalue = \"🙂\" + )";
    let mut e = editor_for(Some("broken.tee"), text, Mode::ViNormal);
    typed(&mut e, ":check");
    key(&mut e, KeyCode::Enter);
    assert!(
        e.message.starts_with("syntax error at 3:16"),
        "{}",
        e.message
    );
    assert_eq!(e.buffer.cursor(), text.find(')').unwrap());
    assert_eq!(e.buffer.revision, 0);
    typed(&mut e, "xA1");
    ctrl(&mut e, 'k');
    assert_eq!(e.message, "Syntax OK");
    assert!(matches!(e.mode, Mode::ViInsert));

    let incomplete = "if true then\nx=1\n";
    for (source, at) in [
        (incomplete, incomplete.len()),
        ("x=1\ny=@", 6),
        ("x=1\ne\u{301}=2", 4), // cursor on the grapheme containing the invalid accent
    ] {
        let mut e = editor_for(Some("broken.tee"), source, Mode::Standard);
        ctrl(&mut e, 'k');
        assert!(e.message.starts_with("syntax error at "), "{}", e.message);
        assert_eq!(e.buffer.cursor(), at);
    }
}

#[test]
fn newline_and_paste_use_the_documents_line_ending() {
    let mut e = editor_for(Some("indent.tee"), "if true then\r\nend", Mode::Standard);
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
fn find_highlights_the_entire_match_without_a_block_cursor_on_the_first_cell() {
    let mut e = editor_for(Some("search.tee"), " abc abc ", Mode::Standard);
    e.show_line_numbers = false;
    let mut view = View::default();
    ctrl(&mut e, 'f');
    typed(&mut e, "abc");
    for (keycode, modifiers, start) in [
        (KeyCode::Enter, KeyModifiers::NONE, 1),
        (KeyCode::F(3), KeyModifiers::NONE, 5),
        (KeyCode::F(3), KeyModifiers::SHIFT, 1),
    ] {
        modified(&mut e, keycode, modifiers);
        let screen = rendered(&mut view, &mut e, (40, 8), true);
        for col in 0..9 {
            assert_eq!(
                screen.cell(0, col).unwrap().inverse(),
                (start..start + 3).contains(&col)
            );
        }
        assert_eq!(screen.cursor_position(), (0, start));
        assert!(screen.hide_cursor());
    }
    typed(&mut e, "x");
    assert_eq!(e.buffer.text(), " xabc abc ");
    let screen = rendered(&mut view, &mut e, (40, 8), true);
    assert!(!screen.hide_cursor());
    assert!(!screen.cell(0, 2).unwrap().inverse());
}

#[test]
fn vi_find_highlights_a_single_wide_character() {
    let mut e = editor("a한b", Mode::ViNormal);
    e.show_line_numbers = false;
    let mut view = View::default();
    typed(&mut e, "/한");
    key(&mut e, KeyCode::Enter);
    let screen = rendered(&mut view, &mut e, (40, 8), false);
    assert_eq!(screen.cell(0, 1).unwrap().contents(), "한");
    assert!(screen.cell(0, 1).unwrap().inverse());
    assert!(!screen.cell(0, 3).unwrap().inverse());
    assert!(screen.hide_cursor());
    typed(&mut e, "l");
    assert!(!rendered(&mut view, &mut e, (40, 8), false).hide_cursor());
}

#[test]
fn system_paste_replaces_the_selection_once_and_preserves_it_for_an_empty_clipboard() {
    let mut e = editor("first\r\nold", Mode::Standard);
    ctrl(&mut e, 'c');
    assert_eq!(e.take_system_copy().as_deref(), Some("first\r\n"));
    key(&mut e, KeyCode::Down);
    modified(&mut e, KeyCode::End, KeyModifiers::SHIFT);
    let selected = e.buffer.selection().unwrap();
    system_paste(&mut e, "");
    assert_eq!(e.buffer.selection(), Some(selected));
    assert_eq!(e.buffer.text(), "first\r\nold");
    system_paste(&mut e, "한글\tA\nB\rC\r\n");
    assert_eq!(e.buffer.text(), "first\r\n한글\tA\r\nB\r\nC\r\n");
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), "first\r\nold");
    ctrl(&mut e, 'x');
    assert_eq!(e.take_system_copy().as_deref(), Some("old\r\n"));
}

#[test]
fn vi_system_paste_accepts_literal_text_and_preserves_the_yank_register() {
    let mut e = editor("abc", Mode::ViNormal);
    typed(&mut e, "yyvl");
    system_paste(&mut e, "");
    assert!(e.mode == Mode::ViVisual);
    system_paste(&mut e, "12dd");
    assert!(e.mode == Mode::ViNormal);
    assert_eq!(e.buffer.text(), "12ddc");
    typed(&mut e, "p");
    assert_eq!(e.buffer.text(), "12ddc\nabc");
    typed(&mut e, "i");
    system_paste(&mut e, ":q!");
    assert_eq!(e.buffer.text(), "12ddc\n:q!abc");
    assert!(!e.quit);
}

#[test]
fn copying_the_current_line_only_publishes_visible_source_text() {
    let mut e = editor("\x1b]0;title\npayload\x07visible\r\nnext", Mode::Standard);
    key(&mut e, KeyCode::Down);
    ctrl(&mut e, 'c');
    assert_eq!(e.take_system_copy().as_deref(), Some("visible\r\n"));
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
fn counted_vi_line_commands_jump_cut_and_restore_one_block() {
    let lines: Vec<_> = (1..=45).map(|n| format!("line {n}")).collect();
    let original = lines.join("\r\n");
    let mut e = editor(&original, Mode::ViNormal);
    typed(&mut e, "30G12d");
    assert_eq!(e.buffer.row(), 29);
    assert_eq!(e.message, "12d");
    typed(&mut e, "d");
    assert_eq!(e.buffer.rows(), 33);
    assert_eq!(e.buffer.line(29), "line 42");
    typed(&mut e, "u");
    assert_eq!(e.buffer.text(), original);
    ctrl(&mut e, 'r');
    typed(&mut e, "29ggp");
    assert_eq!(e.buffer.text(), original);
    typed(&mut e, "gg2y3yG2p");
    let block = lines[..6].join("\r\n");
    assert_eq!(e.buffer.text(), format!("{original}\r\n{block}\r\n{block}"));
    typed(&mut e, "u");
    assert_eq!(e.buffer.text(), original);
}

#[test]
fn vi_number_enter_jumps_like_number_g() {
    let source = (1..=15)
        .map(|n| format!("  line {n}"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let mut e = editor(&source, Mode::ViNormal);
    for (number, row) in [("12", 11), ("1", 0), ("999", 14)] {
        typed(&mut e, number);
        typed(&mut e, "G");
        let expected = e.buffer.cursor();
        typed(&mut e, "5Gll");
        typed(&mut e, number);
        key(&mut e, KeyCode::Enter);
        assert_eq!(e.buffer.cursor(), expected);
        assert_eq!(e.buffer.row(), row);
    }
    typed(&mut e, "5Gll");
    let cursor = e.buffer.cursor();
    for prefix in ["", "12d", "d12", "2y3", "12g"] {
        typed(&mut e, prefix);
        key(&mut e, KeyCode::Enter);
        assert_eq!(e.buffer.cursor(), cursor);
    }
    typed(&mut e, "j");
    assert_eq!(e.buffer.row(), 5);
    assert_eq!(e.buffer.revision, 0);
}

#[test]
fn counted_vi_line_edits_stop_at_eof_and_preserve_line_endings() {
    for (original, shortened) in [
        ("one\r\ntwo\nthree", "one"),
        ("one\r\ntwo\nthree\r\n", "one\r\n"),
    ] {
        let mut e = editor(original, Mode::ViNormal);
        typed(&mut e, "2Gd100d");
        assert_eq!(e.buffer.text(), shortened);
        assert_eq!(e.buffer.row(), 0);
        typed(&mut e, "p");
        assert_eq!(e.buffer.text(), original);
        typed(&mut e, "2u");
        assert_eq!(e.buffer.text(), original);
        typed(&mut e, "gg999dd");
        assert_eq!(e.buffer.text(), "");
        typed(&mut e, "u");
        assert_eq!(e.buffer.text(), original);
    }
}

#[test]
fn counted_vi_motions_and_character_edits_respect_graphemes() {
    let original = "a한e\u{301}👩‍💻z\nsecond word\nthird";
    let mut e = editor(original, Mode::ViNormal);
    typed(&mut e, "3l");
    assert_eq!(e.buffer.cursor(), original.find('👩').unwrap());
    typed(&mut e, "2h2x");
    assert_eq!(e.buffer.line(0), "a👩‍💻z");
    typed(&mut e, "02p");
    assert_eq!(e.buffer.line(0), "a한e\u{301}한e\u{301}👩‍💻z");
    typed(&mut e, "2u");
    assert_eq!(e.buffer.text(), original);
    typed(&mut e, "2");
    ctrl(&mut e, 'r');
    assert_eq!(e.buffer.line(0), "a한e\u{301}한e\u{301}👩‍💻z");
    typed(&mut e, "1G2$");
    assert_eq!(e.buffer.cursor(), e.buffer.end(1) - 1);
    typed(&mut e, "9999999999999999999999999999j");
    assert_eq!(e.buffer.row(), 2);
    typed(&mut e, "gg9999999999999999999999999999p");
    assert!(e.message.contains("too large"));
    typed(&mut e, "10l0");
    assert_eq!(e.buffer.cursor(), 0);
}

#[test]
fn vi_counts_reset_on_cancel_shortcuts_paste_and_mode_changes() {
    let mut e = editor("one two three\nsecond\nthird", Mode::ViNormal);
    typed(&mut e, "2w");
    assert_eq!(e.buffer.cursor(), 8);
    typed(&mut e, "2b");
    assert_eq!(e.buffer.cursor(), 0);
    typed(&mut e, "12d");
    key(&mut e, KeyCode::Esc);
    typed(&mut e, "dd");
    assert_eq!(e.buffer.text(), "second\nthird");
    typed(&mut e, "u5");
    ctrl(&mut e, 'k');
    assert!(matches!(e.panel, Panel::FileMenu(_)));
    key(&mut e, KeyCode::Esc);
    typed(&mut e, "j");
    assert_eq!(e.buffer.row(), 1);
    typed(&mut e, "10");
    paste(&mut e, "2dd");
    assert!(e.message.is_empty());
    typed(&mut e, "G");
    assert_eq!(e.buffer.row(), 2);
    typed(&mut e, "9");
    key(&mut e, KeyCode::F(2));
    typed(&mut e, "42");
    key(&mut e, KeyCode::F(2));
    typed(&mut e, "gg");
    assert_eq!(e.buffer.row(), 0);
    typed(&mut e, "i12");
    key(&mut e, KeyCode::Esc);
    assert!(e.buffer.text().starts_with("12one"));
}

#[test]
fn reedline_word_operators_use_one_document_edit_and_the_shared_register() {
    let original = "한글 two three\r\nfour five";
    let mut e = editor(original, Mode::ViNormal);
    typed(&mut e, "d2w");
    assert_eq!(e.buffer.text(), "three\r\nfour five");
    typed(&mut e, "P");
    assert_eq!(e.buffer.text(), original);
    typed(&mut e, "2u");
    assert_eq!(e.buffer.text(), original);
    typed(&mut e, "wcw둘");
    key(&mut e, KeyCode::Esc);
    assert_eq!(e.buffer.text(), "한글 둘 three\r\nfour five");
    typed(&mut e, "u");
    assert_eq!(e.buffer.text(), original);
    typed(&mut e, "ggywep");
    assert_eq!(e.buffer.text(), "한글한글  two three\r\nfour five");
}

#[test]
fn reedline_text_objects_and_character_search_accept_literal_arguments() {
    let mut e = editor("run((old), \"abc\") 9 / 9", Mode::ViNormal);
    typed(&mut e, "foci(new");
    assert_eq!(e.mode.label(), "VI INSERT");
    key(&mut e, KeyCode::Esc);
    assert_eq!(e.buffer.text(), "run((new), \"abc\") 9 / 9");
    typed(&mut e, "uf\"di\"");
    assert_eq!(e.buffer.text(), "run((old), \"\") 9 / 9");
    typed(&mut e, "02f9");
    assert_eq!(e.buffer.cursor(), e.buffer.text().rfind('9').unwrap());
    typed(&mut e, "F/r:");
    assert_eq!(e.buffer.text(), "run((old), \"\") 9 : 9");

    let mut e = editor("x = a1b1c1", Mode::ViNormal);
    typed(&mut e, "cwkey");
    key(&mut e, KeyCode::Esc);
    assert_eq!(e.buffer.text(), "key = a1b1c1");
    typed(&mut e, "t1;");
    assert_eq!(e.buffer.cursor(), e.buffer.text().find('b').unwrap());
    typed(&mut e, ";,");
    assert_eq!(e.buffer.cursor(), e.buffer.text().find('b').unwrap());

    let mut e = editor("call() + x", Mode::ViNormal);
    typed(&mut e, "ci[");
    assert_eq!(e.mode.label(), "VI NORMAL");
    typed(&mut e, "ci(42");
    key(&mut e, KeyCode::Esc);
    assert_eq!(e.buffer.text(), "call(42) + x");
}

#[test]
fn visual_edits_use_inclusive_graphemes_in_either_direction_and_keep_breakpoints() {
    let source = "a한e\u{301}z\r\nnext\r\nlast";
    let mut e = editor(source, Mode::ViNormal);
    e.buffer.breakpoints.insert(3);
    typed(&mut e, "2lvh");
    assert_eq!(e.mode.label(), "VI VISUAL");
    let range = e.buffer.selection().unwrap();
    assert_eq!(&source[range], "한e\u{301}");
    typed(&mut e, "y");
    assert_eq!(e.mode.label(), "VI NORMAL");
    assert_eq!(e.buffer.cursor(), 1);
    typed(&mut e, "P");
    assert_eq!(e.buffer.line(0), "a한e\u{301}한e\u{301}z");
    typed(&mut e, "uggvjld");
    assert_eq!(e.buffer.text(), "xt\r\nlast");
    assert!(e.buffer.breakpoints.contains(&2));
    typed(&mut e, "u");
    assert_eq!(e.buffer.text(), source);
    assert!(e.buffer.breakpoints.contains(&3));
    typed(&mut e, "ggv");
    ctrl(&mut e, '/');
    assert_eq!(e.buffer.line(0), "// a한e\u{301}z");
    assert_eq!(e.mode.label(), "VI NORMAL");
}

#[test]
fn interrupting_a_reedline_operator_drops_its_argument_and_preserves_editor_shortcuts() {
    let mut e = editor("one two\r\nthree four", Mode::ViNormal);
    typed(&mut e, "d2f");
    ctrl(&mut e, 'k');
    assert!(matches!(e.panel, Panel::FileMenu(_)));
    typed(&mut e, "7");
    typed(&mut e, "w");
    assert_eq!(e.buffer.cursor(), 4);
    typed(&mut e, "vld");
    assert_eq!(e.buffer.line(0), "one o");
    typed(&mut e, "u2d");
    e.select_source(0, 0);
    typed(&mut e, "w");
    assert_eq!(e.buffer.cursor(), 4);
    typed(&mut e, "v");
    key(&mut e, KeyCode::Esc);
    assert!(e.buffer.selection().is_none());
    typed(&mut e, "G?one");
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.buffer.cursor(), 0);
}

#[test]
fn visual_yank_of_mouse_selection_publishes_plain_source_once() {
    let source = "(\x1b[31m한\x1b[0m)";
    let mut e = editor(source, Mode::ViNormal);
    e.select_source(source.len() - 1, 1);
    typed(&mut e, "vy");
    assert_eq!(e.take_system_copy().as_deref(), Some("한"));
    assert_eq!(e.take_system_copy(), None);
    assert_eq!(e.buffer.text(), source);
}

#[test]
fn visual_mode_extends_mouse_selections_and_replaces_text_across_mixed_line_endings() {
    let source = "a한\r\nbc\rd";
    let mut e = editor(source, Mode::ViNormal);
    let last = source.find('d').unwrap();
    for (anchor, head) in [(1, last), (last, 1)] {
        e.select_source(anchor, head);
        typed(&mut e, "v");
        assert_eq!(e.buffer.selection(), Some(1..last));
        typed(&mut e, "rX");
        assert_eq!(e.buffer.text(), "aX\r\nXX\rd");
        assert_eq!(e.mode.label(), "VI NORMAL");
        typed(&mut e, "u");
        assert_eq!(e.buffer.text(), source);
    }
}

#[test]
fn counted_vi_search_wraps_in_both_directions() {
    let mut e = editor("hit hit hit hit", Mode::ViNormal);
    typed(&mut e, "/hit");
    key(&mut e, KeyCode::Enter);
    typed(&mut e, "3n");
    assert_eq!(e.buffer.cursor(), 12);
    typed(&mut e, "2N");
    assert_eq!(e.buffer.cursor(), 4);
    typed(&mut e, "1000000001n");
    assert_eq!(e.buffer.cursor(), 8);
}

#[test]
fn closing_an_untitled_tab_can_save_as_and_a_failed_save_cancels_quit() {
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
    assert!(
        matches!(&e.panel, Panel::Browser(b) if b.directory == std::env::current_dir().unwrap())
    );
    prompt_value(&mut e, &second);
    assert_eq!(e.tabs().len(), 2);
    modified(&mut e, KeyCode::Left, KeyModifiers::ALT);
    ctrl(&mut e, 'w');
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
fn file_browser_opens_another_tab_and_reuses_it_without_losing_edits() {
    let dir = Scratch::new();
    let current = dir.path("a.tee");
    let nested = dir.path("하위 폴더");
    fs::create_dir(&nested).unwrap();
    fs::write(&current, "original").unwrap();
    fs::write(nested.join("example.txt"), "new document").unwrap();
    let mut e = Editor::new(ScriptFile::open(current.clone()).unwrap(), Mode::Standard);
    paste(&mut e, "dirty ");
    ctrl(&mut e, 'o');
    let Panel::Browser(browser) = &e.panel else {
        panic!("expected file browser")
    };
    assert_eq!(browser.directory, dir.0);
    assert_eq!(browser.entries[browser.selected].name, "a.tee");
    assert_eq!(browser.entries[1].name, "하위 폴더");
    key(&mut e, KeyCode::Up);
    key(&mut e, KeyCode::Enter);
    assert!(matches!(&e.panel, Panel::Browser(b) if b.directory == nested));
    key(&mut e, KeyCode::Backspace);
    assert!(matches!(&e.panel, Panel::Browser(b) if b.entries[b.selected].name == "하위 폴더"));
    key(&mut e, KeyCode::Enter);
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.buffer.text(), "new document");
    assert_eq!(e.tabs().len(), 2);
    assert_eq!(fs::read_to_string(&current).unwrap(), "original");
    modified(&mut e, KeyCode::Left, KeyModifiers::ALT);
    assert_eq!(e.buffer.text(), "dirty original");
    assert_eq!(e.file.path.as_ref(), Some(&current));
    ctrl(&mut e, 'o');
    paste(&mut e, "하위 폴더/example.txt");
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.buffer.text(), "new document");
    assert_eq!(e.tabs().len(), 2);
    modified(&mut e, KeyCode::Left, KeyModifiers::ALT);
    ctrl(&mut e, 's');
    assert_eq!(fs::read_to_string(current).unwrap(), "dirty original");
}

#[test]
fn file_browser_handles_unreadable_or_vanished_files_and_allows_a_new_typed_path() {
    let dir = Scratch::new();
    let current = dir.path("a.tee");
    let target = dir.path("b.tee");
    fs::write(&current, "original").unwrap();
    fs::write(&target, [0xff]).unwrap();
    let mut e = Editor::new(ScriptFile::open(current).unwrap(), Mode::ViNormal);
    typed(&mut e, ":e");
    key(&mut e, KeyCode::Enter);
    key(&mut e, KeyCode::End);
    key(&mut e, KeyCode::Enter);
    assert!(matches!(&e.panel, Panel::Browser(_)));
    assert!(e.message.contains("b.tee"));
    key(&mut e, KeyCode::Esc);
    typed(&mut e, "i!");
    key(&mut e, KeyCode::Esc);
    ctrl(&mut e, 'o');
    key(&mut e, KeyCode::End);
    fs::remove_file(&target).unwrap();
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.buffer.text(), "!original");
    assert!(e.message.contains("no longer exists"));
    typed(&mut e, "new name.tee");
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.tabs().len(), 2);
    let new = dir.path("new name.tee");
    assert_eq!(e.file.path.as_ref(), Some(&new));
    assert!(e.buffer.text().is_empty() && !new.exists());
}

#[test]
fn file_browser_finds_the_parent_after_opening_an_empty_directory_via_dot_dot() {
    let dir = Scratch::new();
    let empty = dir.path("empty");
    fs::create_dir(&empty).unwrap();
    let file = ScriptFile::open(empty.join("../empty/draft.tee")).unwrap();
    let mut e = Editor::new(file, Mode::Standard);
    ctrl(&mut e, 'o');
    assert!(
        matches!(&e.panel, Panel::Browser(b) if b.entries.len() == 1 && b.entries[0].name == "..")
    );
    key(&mut e, KeyCode::Enter);
    assert!(
        matches!(&e.panel, Panel::Browser(b) if path_key(&b.directory) == path_key(&dir.0)
        && b.entries[b.selected].name == "empty")
    );
}

#[cfg(unix)]
#[test]
fn file_browser_preserves_native_names_and_the_route_through_a_directory_symlink() {
    use std::ffi::OsStr;
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    let dir = Scratch::new();
    let target = dir.path("nested");
    let link = dir.path("link");
    fs::create_dir(&target).unwrap();
    symlink(&target, &link).unwrap();
    let name = if cfg!(target_os = "linux") {
        OsStr::from_bytes(b"script-\xff.tee")
    } else {
        OsStr::new("작업 파일.tee")
    };
    fs::write(target.join(name), "return 7").unwrap();
    let mut e = Editor::new(
        ScriptFile::open(dir.path("draft.tee")).unwrap(),
        Mode::ViInsert,
    );
    ctrl(&mut e, 'o');
    key(&mut e, KeyCode::Enter);
    assert!(matches!(&e.panel, Panel::Browser(b) if b.directory == link));
    key(&mut e, KeyCode::Left);
    key(&mut e, KeyCode::Enter);
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.file.path.as_deref(), Some(link.join(name).as_path()));
    assert_eq!(e.buffer.text(), "return 7");
}

#[test]
fn session_restores_saved_paths_and_carets_while_skipping_unavailable_files() {
    let dir = Scratch::new();
    let state = dir.path("state");
    let first = dir.path("first.tee");
    let missing = dir.path("gone.tee");
    let invalid = dir.path("binary");
    #[cfg(unix)]
    let last = dir.path("작업\t문서\n이름.txt");
    #[cfg(windows)]
    let last = dir.path("작업 문서 이름.txt");
    let draft = dir.path("never-saved.tee");
    let paths = vec![
        first.clone(),
        missing.clone(),
        invalid.clone(),
        last.clone(),
        draft,
    ];
    for path in &paths[..4] {
        fs::write(path, "first\n한\t글abc\nlast").unwrap();
    }
    let mut e = Editor::from_paths(Mode::Standard, paths).unwrap();
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::Right);
    key(&mut e, KeyCode::Right);
    let first_cursor = e.buffer.cursor();
    ctrl(&mut e, 'n');
    typed(&mut e, "private draft");
    e.select_tab(3);
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::End);
    ctrl(&mut e, 'q');
    typed(&mut e, "d");
    assert!(e.quit);
    e.save_session(&state).unwrap();
    let data = fs::read(state.join("session")).unwrap();
    assert!(!data
        .windows(b"private draft".len())
        .any(|w| w == b"private draft"));
    assert!(!data
        .windows(b"never-saved".len())
        .any(|w| w == b"never-saved"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(state.join("session"))
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
    }
    fs::remove_file(missing).unwrap();
    fs::write(invalid, [0xff]).unwrap();
    fs::write(&last, "changed").unwrap();
    let restored = Editor::from_session(Mode::Standard, &state).unwrap();
    assert_eq!((restored.tabs().len(), restored.active_tab()), (2, 1));
    assert_eq!(restored.tabs()[0].file.path.as_ref(), Some(&first));
    assert_eq!(restored.tabs()[0].buffer.cursor(), first_cursor);
    assert_eq!(restored.file.path.as_ref(), Some(&last));
    assert_eq!(restored.buffer.text(), "changed");
    assert_eq!(restored.buffer.cursor(), "changed".len());
    assert!(restored.syntax.is_none());
    let vi = Editor::from_session(Mode::ViNormal, &state).unwrap();
    assert_eq!(vi.buffer.cursor(), "change".len());
}

#[test]
fn session_tracks_save_as_and_starts_blank_if_nothing_remains() {
    let dir = Scratch::new();
    let state = dir.path("state");
    let saved = dir.path("saved.tee");
    let mut e = Editor::from_session(Mode::Standard, &state).unwrap();
    assert!(e.file.path.is_none());
    typed(&mut e, "return 7");
    ctrl(&mut e, 'q');
    typed(&mut e, "s");
    prompt_value(&mut e, &saved);
    assert!(e.quit);
    e.save_session(&state).unwrap();
    let restored = Editor::from_session(Mode::Standard, &state).unwrap();
    assert_eq!(restored.file.path.as_ref(), Some(&saved));
    assert_eq!(restored.buffer.text(), "return 7");
    fs::remove_file(saved).unwrap();
    let blank = Editor::from_session(Mode::Standard, &state).unwrap();
    assert_eq!(blank.tabs().len(), 1);
    assert!(blank.file.path.is_none() && !blank.dirty());
}

#[test]
fn session_restores_file_pane_widths_visible_group_and_view_settings() {
    let dir = Scratch::new();
    let state = dir.path("state");
    let paths = ["a", "b", "c", "d"].map(|name| dir.path(name));
    for path in &paths {
        fs::write(path, "0123456789".repeat(30)).unwrap();
    }
    let mut e = Editor::from_paths(Mode::Standard, paths.to_vec()).unwrap();
    let mut view = View::default();
    e.split_open_files();
    e.set_divider_ratio(4, 1, (1, 3));
    e.set_divider_ratio(4, 2, (3, 5));
    e.set_divider_ratio(2, 1, (1, 4));
    e.set_pane_preference(Some(6));
    e.variables_right = true;
    e.preferred_variables_cols = Some(32);
    modified(&mut e, KeyCode::Char('n'), KeyModifiers::ALT);
    modified(&mut e, KeyCode::Char('w'), KeyModifiers::ALT);
    e.select_tab(3);
    let size = (33, 9);
    rendered(&mut view, &mut e, size, false);
    e.select_tab(2);
    view.handle(&mut e, mouse(MouseEventKind::ScrollDown, 6, 2), size);
    let before = rendered(&mut view, &mut e, size, false);
    assert!(e.buffer.view.viewport.wrap_offset > 0);
    view.handle(
        &mut e,
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        size,
    );
    e.save_session(&state).unwrap();
    let mut restored = Editor::from_session(Mode::Standard, &state).unwrap();
    assert!(restored.file_panes && restored.wrap_source && !restored.show_line_numbers);
    assert_eq!((restored.active_tab(), restored.first_file_pane), (2, 2));
    assert_eq!(restored.pane_preference(), Some(6));
    assert!(restored.variables_right);
    assert_eq!(restored.preferred_variables_cols, Some(32));
    let mut new_view = View::default();
    let after = rendered(&mut new_view, &mut restored, size, false);
    assert_eq!(after.contents(), before.contents());
    assert_eq!(after.hide_cursor(), before.hide_cursor());
    for width in [100, 140, 27, 3] {
        let size = (width, 12);
        let a = rendered(&mut view, &mut e, size, false);
        let b = rendered(&mut new_view, &mut restored, size, false);
        assert_eq!(a.contents(), b.contents());
    }
}

#[test]
fn old_panel_heights_restore_output_or_fall_back_to_terminal() {
    let dir = Scratch::new();
    for (output, expected) in [(6, 6), (0, 8)] {
        fs::write(
            dir.path("session"),
            format!("flatcode-tabs-v1\0@layout 0 1 0 8 {output} 26\0"),
        )
        .unwrap();
        let e = Editor::from_session(Mode::Standard, &dir.0).unwrap();
        assert_eq!(e.pane_preference(), Some(expected));
        assert_eq!(e.preferred_variables_cols, Some(26));
        assert!(!e.variables_right);
    }
}

#[test]
fn session_restores_both_views_of_a_file_and_the_focused_side() {
    let dir = Scratch::new();
    let state = dir.path("state");
    let path = dir.path("rows.tee");
    let lines: String = (1..=40)
        .map(|n| format!("// row {n:02} {}\n", "x".repeat(80)))
        .collect();
    fs::write(&path, lines).unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![path]).unwrap();
    let mut view = View::default();
    let size = (85, 12);
    ctrl(&mut e, '4');
    e.set_divider_ratio(2, 1, (1, 3));
    e.buffer.go_to_source(36, 76);
    rendered(&mut view, &mut e, size, false);
    ctrl(&mut e, 'l');
    e.buffer.go_to_source(4, 2);
    let before = rendered(&mut view, &mut e, size, false);
    assert_eq!(e.buffer.split_side(), Some(Side::Left));
    assert!(e.buffer.view_on(Side::Right).viewport.left > 0);
    e.save_session(&state).unwrap();
    let mut restored = Editor::from_session(Mode::Standard, &state).unwrap();
    let after = rendered(&mut View::default(), &mut restored, size, false);
    assert_eq!(after.contents(), before.contents());
    assert_eq!(after.cursor_position(), before.cursor_position());
    ctrl(&mut restored, 'l');
    assert_eq!(restored.buffer.split_side(), Some(Side::Right));
    assert_eq!((restored.buffer.row(), restored.buffer.column()), (35, 76));
    restored.save_session(&state).unwrap();
    let right = Editor::from_session(Mode::Standard, &state).unwrap();
    assert_eq!(right.buffer.split_side(), Some(Side::Right));
    assert_eq!(right.buffer.view_on(Side::Left).cursor(), e.buffer.cursor());
}

#[test]
fn session_reopens_the_compared_pair_and_handles_missing_files() {
    let dir = Scratch::new();
    let state = dir.path("state");
    let paths = ["a", "b", "c"].map(|name| dir.path(name));
    for path in &paths {
        fs::write(path, "line\n".repeat(40)).unwrap();
    }
    let mut e = Editor::from_paths(Mode::Standard, paths.to_vec()).unwrap();
    ctrl(&mut e, '4');
    e.split_open_files();
    e.select_tab(1);
    typed(&mut e, "discard");
    e.select_tab(0);
    ctrl(&mut e, 'd');
    key(&mut e, KeyCode::Tab);
    key(&mut e, KeyCode::End);
    let cursor = e.diff.as_ref().unwrap().cursor;
    ctrl(&mut e, 'q');
    typed(&mut e, "d");
    assert!(e.quit);
    e.save_session(&state).unwrap();
    fs::remove_file(&paths[1]).unwrap();
    let mut restored = Editor::from_session(Mode::Standard, &state).unwrap();
    let diff = restored.diff.as_ref().unwrap();
    assert_eq!((diff.right_tab, diff.cursor), (1, cursor));
    key(&mut restored, KeyCode::Esc);
    assert!(restored.file_panes);
    ctrl(&mut restored, 'p');
    assert_eq!(restored.buffer.split_side(), Some(Side::Right));
    fs::remove_file(&paths[2]).unwrap();
    let one = Editor::from_session(Mode::Standard, &state).unwrap();
    assert!(one.diff.is_none() && !one.file_panes);
    assert_eq!(one.tabs().len(), 1);
}

#[test]
fn sessions_without_layout_records_load_and_invalid_dividers_are_ignored() {
    let dir = Scratch::new();
    let path = dir.path("old.tee");
    fs::write(&path, "line\ntext").unwrap();
    let old = format!("flatcode-tabs-v1\x001\t1\t2\t{}\0", path.display());
    fs::write(dir.path("session"), &old).unwrap();
    let old_editor = Editor::from_session(Mode::Standard, &dir.0).unwrap();
    assert_eq!(
        (old_editor.buffer.row(), old_editor.buffer.column()),
        (1, 2)
    );
    assert!(old_editor.show_line_numbers && !old_editor.wrap_source && !old_editor.file_panes);
    fs::write(
        dir.path("session"),
        format!("{old}@mirror 1 0\0@dividers 3 4 1 4\0@view bad\0"),
    )
    .unwrap();
    let mut e = Editor::from_session(Mode::Standard, &dir.0).unwrap();
    assert_eq!(e.divider_ratio(2, 1), (1, 2));
    e.file_panes = true;
    assert_eq!(e.divider_ratio(3, 1), (1, 3));
}

#[test]
fn tabs_keep_selection_undo_and_breakpoints_and_share_the_clipboard() {
    let dir = Scratch::new();
    let a = dir.path("a.tee");
    let b = dir.path("b.tee");
    fs::write(&a, "one\ntwo").unwrap();
    fs::write(&b, "B").unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![a.clone(), b.clone(), a]).unwrap();
    assert_eq!((e.tabs().len(), e.active_tab()), (2, 0));
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::End);
    typed(&mut e, "!");
    key(&mut e, KeyCode::F(9));
    modified(&mut e, KeyCode::Home, KeyModifiers::SHIFT);
    ctrl(&mut e, 'c');
    let cursor = e.buffer.cursor();
    let selection = e.buffer.selection();
    modified(&mut e, KeyCode::Tab, KeyModifiers::CONTROL);
    assert!(e.buffer.breakpoints.is_empty());
    ctrl(&mut e, 'v');
    assert_eq!(e.buffer.text(), "two!B");
    ctrl(&mut e, 's');
    modified(
        &mut e,
        KeyCode::BackTab,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert_eq!(
        (e.buffer.cursor(), e.buffer.selection()),
        (cursor, selection)
    );
    assert!(e.buffer.breakpoints.contains(&2));
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), "one\ntwo");
    assert_eq!(fs::read_to_string(b).unwrap(), "two!B");
}

#[test]
fn splitting_preserves_each_selection_with_one_file_and_one_undo_history() {
    let dir = Scratch::new();
    let path = dir.path("shared.tee");
    fs::write(&path, "first\r\n가나다\r\ntail").unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![path.clone()]).unwrap();
    let at = e.buffer.start(1) + "가".len();
    e.buffer.go(at, false);
    modified(&mut e, KeyCode::Right, KeyModifiers::SHIFT);
    key(&mut e, KeyCode::F(9));
    ctrl(&mut e, '\\');
    assert_eq!(e.buffer.split_side(), Some(Side::Right));
    assert_eq!(e.tabs().len(), 1);
    modified(&mut e, KeyCode::Home, KeyModifiers::CONTROL);
    paste(&mut e, "앞\n");
    let after_prefix = e.buffer.cursor();
    ctrl(&mut e, 'l');
    assert_eq!(&e.buffer.text()[e.buffer.selection().unwrap()], "나");
    assert!(e.buffer.breakpoints.contains(&3));
    typed(&mut e, "X");
    assert_eq!(e.buffer.text(), "앞\r\nfirst\r\n가X다\r\ntail");
    ctrl(&mut e, 'l');
    assert_eq!(e.buffer.cursor(), after_prefix);
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), "앞\r\nfirst\r\n가나다\r\ntail");
    ctrl(&mut e, 'y');
    ctrl(&mut e, 's');
    let before_close = e.buffer.cursor();
    ctrl(&mut e, '4');
    assert_eq!(e.buffer.split_side(), None);
    assert_eq!(e.buffer.cursor(), before_close);
    assert!(!e.dirty());
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "앞\r\nfirst\r\n가X다\r\ntail"
    );
}

#[test]
fn a_parked_selection_tracks_rewrites_and_stays_on_grapheme_boundaries() {
    let original = "head\r\n가e\u{301}👩‍💻끝\r\ntail";
    let mut b = Buffer::new(original.into());
    let first = original.find("e\u{301}").unwrap();
    let last = original.find('끝').unwrap();
    b.go(first, false);
    b.go(last, true);
    b.view.viewport.top = 1;
    b.open_split();
    b.go(0, false);
    let after = original.replacen("head", "head\r\n새 줄", 1);
    b.replace(0..original.len(), &after, 0);
    let selection = b.view_on(Side::Left).selection(&b).unwrap();
    assert_eq!(&b.text()[selection.clone()], "e\u{301}👩‍💻");
    assert_eq!(b.view_on(Side::Left).viewport.top, 2);
    b.replace(selection.end..selection.end, "!", selection.end + 1);
    assert_eq!(b.view_on(Side::Left).selection(&b), Some(selection.clone()));
    b.replace(selection.start..selection.end, "", selection.start);
    assert_eq!(b.view_on(Side::Left).selection(&b), None);
    b.replace(0..b.text().len(), "", 0);
    b.focus_side(Side::Left);
    assert_eq!((b.cursor(), b.view.viewport.top), (0, 0));
    // Deleting between CR and LF joins them into a single grapheme.
    b.insert("\rX\n한");
    b.go(1, false);
    b.focus_side(Side::Right);
    b.replace(1..2, "", 1);
    b.focus_side(Side::Left);
    assert_eq!((b.text(), b.cursor()), ("\r\n한", 2));
}

#[test]
fn split_wheel_drag_and_horizontal_clipping_use_the_pane_under_the_pointer() {
    let lines = (0..40)
        .map(|i| format!("row{i:02} 한글 abcdefghijklmnopqrstuvwxyz\n"))
        .collect::<String>();
    let mut e = editor(&lines, Mode::Standard);
    let mut view = View::default();
    let size = (49, 8);
    let render = |view: &mut View, e: &mut Editor| {
        let mut frame = Vec::new();
        view.draw(&mut frame, e, size, false).unwrap();
        let mut parser =
            vt100::Parser::new(size.1.try_into().unwrap(), size.0.try_into().unwrap(), 0);
        parser.process(&frame);
        parser.screen().clone()
    };
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    ctrl(&mut e, '4');
    view.handle(&mut e, mouse(MouseEventKind::ScrollDown, 2, 1), size);
    let screen = render(&mut view, &mut e);
    assert!(screen.contents_between(0, 0, 0, 24).contains("row03"));
    assert_eq!(screen.contents_between(0, 24, 0, 25), "│");
    assert!(screen.contents_between(0, 25, 0, 49).contains("row00"));
    assert_eq!(screen.cursor_position(), (0, 29));
    view.handle(&mut e, mouse(down, 31, 1), size);
    view.handle(&mut e, mouse(up, 0, 1), size); // Clamp to the start of the right pane.
    assert_eq!(&e.buffer.text()[e.buffer.selection().unwrap()], "ro");
    assert_eq!(e.buffer.split_side(), Some(Side::Right));
    view.handle(
        &mut e,
        Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)),
        size,
    );
    assert!(render(&mut view, &mut e)
        .contents_between(0, 0, 0, 24)
        .contains("row03"));
    view.handle(&mut e, mouse(down, 10, 0), size);
    view.handle(&mut e, mouse(up, 10, 0), size);
    assert_eq!((e.buffer.row(), e.buffer.column()), (3, 6));
    key(&mut e, KeyCode::End);
    let screen = render(&mut view, &mut e);
    assert!(screen
        .contents_between(0, 0, 0, 24)
        .trim_end()
        .ends_with("xyz"));
    assert!(screen.contents_between(0, 25, 0, 49).contains("row00"));
    view.handle(&mut e, mouse(down, 24, 0), size);
    assert_eq!(e.buffer.split_side(), Some(Side::Left)); // The divider is not a document cell.
    for small in [(3, 3), (2, 2), (1, 1), (0, 0)] {
        view.draw(&mut Vec::new(), &mut e, small, false).unwrap();
    }
    assert!(render(&mut view, &mut e)
        .contents_between(0, 25, 0, 49)
        .contains("row00"));
}

#[test]
fn vi_splits_belong_to_the_tab_and_survive_the_diff_view() {
    let mut e = editor("zero\none\ntwo\nthree", Mode::ViNormal);
    typed(&mut e, ":vsplit");
    key(&mut e, KeyCode::Enter);
    typed(&mut e, "3G");
    assert_eq!(e.buffer.row(), 2);
    ctrl(&mut e, 'l');
    assert_eq!(e.buffer.row(), 0);
    ctrl(&mut e, 'n');
    assert_eq!(e.buffer.split_side(), None);
    modified(&mut e, KeyCode::Left, KeyModifiers::ALT);
    ctrl(&mut e, 'd');
    assert!(e.diff.is_some());
    key(&mut e, KeyCode::Esc);
    assert_eq!(e.buffer.split_side(), Some(Side::Left));
    typed(&mut e, "9"); // A partial vi count belongs to the pane where it was typed.
    ctrl(&mut e, 'l');
    typed(&mut e, "k");
    assert_eq!(e.buffer.row(), 1);
    typed(&mut e, ":only");
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.buffer.split_side(), None);
    assert_eq!(e.buffer.row(), 1);
}

#[test]
fn opening_a_file_keeps_an_explicitly_split_untitled_tab() {
    let dir = Scratch::new();
    let path = dir.path("other.tee");
    fs::write(&path, "return 1").unwrap();
    let mut e = Editor::new(ScriptFile::default(), Mode::Standard);
    ctrl(&mut e, '4');
    ctrl(&mut e, 'o');
    prompt_value(&mut e, &path);
    assert_eq!((e.active_tab(), e.tabs().len()), (1, 2));
    assert_eq!(e.buffer.split_side(), None);
    modified(&mut e, KeyCode::Left, KeyModifiers::ALT);
    assert_eq!(e.buffer.split_side(), Some(Side::Right));
    assert!(e.file.path.is_none());
}

#[test]
fn double_clicking_file_tabs_toggles_split_and_keeps_the_clicked_file_active() {
    let dir = Scratch::new();
    let mut e =
        Editor::from_paths(Mode::Standard, vec![dir.path("a.txt"), dir.path("b.txt")]).unwrap();
    typed(&mut e, "unsaved");
    let mut view = View::default();
    let size = (81, 12);
    let click = |view: &mut View, e: &mut Editor, x| {
        click_with(view, e, size, x, 0, KeyModifiers::NONE);
    };

    click(&mut view, &mut e, 28); // second tab
    assert_eq!((e.active_tab(), e.file_panes), (1, false));
    click(&mut view, &mut e, 28);
    assert_eq!((e.active_tab(), e.file_panes), (1, true));
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(0, 40, 0, 41), "│");
    click(&mut view, &mut e, 40);
    click(&mut view, &mut e, 40);
    assert_eq!((e.active_tab(), e.file_panes), (1, true));

    // Column 28 now belongs to the first file's aligned pane header.
    click(&mut view, &mut e, 28);
    assert_eq!((e.active_tab(), e.file_panes), (0, true));
    click(&mut view, &mut e, 28);
    assert_eq!((e.active_tab(), e.file_panes), (0, false));
    assert_eq!(e.buffer.text(), "unsaved");
    assert!(e.dirty());
}

#[test]
fn narrow_file_tabs_stay_under_the_pointer_between_clicks() {
    let dir = Scratch::new();
    let paths = ["a", "b", "c", "d"].map(|name| dir.path(name));
    let mut e = Editor::from_paths(Mode::Standard, paths.to_vec()).unwrap();
    e.select_tab(3);
    let mut view = View::default();
    let size = (27, 7);
    for _ in 0..2 {
        let screen = rendered(&mut view, &mut e, size, false);
        assert!(screen.contents_between(0, 0, 0, 12).contains("3 c"));
        click_with(&mut view, &mut e, size, 2, 0, KeyModifiers::NONE);
        assert_eq!(e.active_tab(), 2);
    }
    assert!(e.file_panes);
}

#[test]
fn dragging_a_title_moves_the_whole_document_and_shifts_its_neighbors() {
    let dir = Scratch::new();
    let paths = ["가.txt", "b.txt", "c.txt"].map(|name| dir.path(name));
    let mut e = Editor::from_paths(Mode::Standard, paths.to_vec()).unwrap();
    typed(&mut e, "한글");
    e.buffer.breakpoints.insert(1);
    e.select_source(0, 3);
    e.select_tab(1);
    let mut view = View::default();
    let size = (81, 12);
    let left = MouseButton::Left;
    // A quick click followed by a drag must not trigger the split shortcut.
    click_with(&mut view, &mut e, size, 3, 0, KeyModifiers::NONE);
    view.handle(&mut e, mouse(MouseEventKind::Down(left), 3, 0), size);
    view.handle(&mut e, mouse(MouseEventKind::Drag(left), 56, 0), size);
    let screen = rendered(&mut view, &mut e, size, false);
    assert!(screen.contents_between(0, 0, 0, 26).contains("1 b.txt"));
    assert!(screen.contents_between(0, 26, 0, 52).contains("2 c.txt"));
    assert!(screen.contents_between(0, 52, 0, 78).contains("3* 가.txt"));
    view.handle(&mut e, mouse(MouseEventKind::Up(left), 56, 0), size);
    assert_eq!(e.active_tab(), 2);
    assert_eq!(e.file.path.as_ref(), Some(&paths[0]));
    assert_eq!(e.buffer.selection(), Some(0..3));
    assert!(e.buffer.breakpoints.contains(&1));
    click_with(&mut view, &mut e, size, 56, 0, KeyModifiers::NONE);
    assert!(
        !e.file_panes,
        "a drag is not the first half of a double-click"
    );
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), "");
}

#[test]
fn dragging_a_split_title_uses_pane_widths_and_can_be_canceled() {
    let dir = Scratch::new();
    let paths = ["a", "b", "c"].map(|name| dir.path(name));
    for (path, text) in paths.iter().zip(["alpha", "bravo", "charlie"]) {
        fs::write(path, text).unwrap();
    }
    let mut e = Editor::from_paths(Mode::Standard, paths.to_vec()).unwrap();
    e.split_open_files();
    e.set_divider_ratio(3, 1, (1, 9));
    let size = (83, 12); // The second pane begins at column 18.
    let mut view = View::default();
    let left = MouseButton::Left;
    for (escape, release_row, expected) in [(true, 0, 2), (false, 1, 2), (false, 0, 1)] {
        view.handle(&mut e, mouse(MouseEventKind::Down(left), 60, 0), size);
        view.handle(&mut e, mouse(MouseEventKind::Drag(left), 20, 0), size);
        let screen = rendered(&mut view, &mut e, size, false);
        assert!(screen.contents_between(0, 18, 0, 55).contains("2 c"));
        assert!(screen.contents_between(1, 18, 1, 55).contains("charlie"));
        assert!(screen.contents_between(1, 56, 1, 83).contains("bravo"));
        if escape {
            view.handle(
                &mut e,
                Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                size,
            );
        }
        view.handle(
            &mut e,
            mouse(MouseEventKind::Up(left), 20, release_row),
            size,
        );
        assert_eq!(e.active_tab(), expected);
        assert_eq!(e.file.path.as_ref(), Some(&paths[2]));
        assert!(e.file_panes);
        assert_eq!(e.divider_ratio(3, 1), (1, 9));
    }
}

#[test]
fn dragging_at_the_screen_edges_reaches_hidden_tabs_and_stops_on_release() {
    use std::time::{Duration, Instant};
    let dir = Scratch::new();
    let paths = ["a", "b", "c", "d"].map(|name| dir.path(name));
    for split in [false, true] {
        let mut e = Editor::from_paths(Mode::Standard, paths.to_vec()).unwrap();
        e.file_panes = split;
        let mut view = View::default();
        let size = (25, 8);
        let left = MouseButton::Left;
        for (from, edge, goal) in [(2, 24, 3), (16, 0, 0)] {
            view.handle(&mut e, mouse(MouseEventKind::Down(left), from, 0), size);
            view.handle(&mut e, mouse(MouseEventKind::Drag(left), edge, 0), size);
            for n in 1..=2 {
                rendered(&mut view, &mut e, size, false);
                assert!(view.tick_selection(&mut e, size, Instant::now() + Duration::from_secs(n)));
            }
            rendered(&mut view, &mut e, size, false);
            view.handle(&mut e, mouse(MouseEventKind::Up(left), edge, 0), size);
            assert_eq!(e.active_tab(), goal);
            assert_eq!(e.file.path.as_ref(), Some(&paths[0]));
            assert!(view.poll_interval(None).is_none());
        }
    }
}

#[test]
fn file_tab_clicks_on_different_tabs_or_with_modifiers_do_not_split() {
    let mut e = editor("", Mode::Standard);
    ctrl(&mut e, 'n');
    let mut view = View::default();
    for (x, modifiers) in [
        (2, KeyModifiers::NONE),
        (28, KeyModifiers::NONE),
        (28, KeyModifiers::CONTROL),
        (28, KeyModifiers::NONE),
    ] {
        click_with(&mut view, &mut e, (81, 12), x, 0, modifiers);
        assert!(!e.file_panes);
    }
    assert_eq!(e.active_tab(), 1);
}

#[test]
fn file_panes_scroll_and_copy_text_from_the_pane_under_the_pointer() {
    let dir = Scratch::new();
    let paths = ["left.tee", "middle.txt", "right.txt"].map(|name| dir.path(name));
    fs::write(&paths[0], "return 10").unwrap();
    let middle = (0..120)
        .map(|n| format!("middle{n:03}\n"))
        .collect::<String>();
    fs::write(&paths[1], &middle).unwrap();
    fs::write(&paths[2], "한글 tail").unwrap();
    let mut e = Editor::from_paths(Mode::Standard, paths.to_vec()).unwrap();
    ctrl(&mut e, 'p');
    let mut view = View::default();
    let size = (62, 9);
    let screen = rendered(&mut view, &mut e, size, true);
    for (i, (name, first_line)) in [
        ("left.tee", "return 10"),
        ("middle.txt", "middle000"),
        ("right.txt", "한글 tail"),
    ]
    .iter()
    .enumerate()
    {
        let x = i as u16 * 21;
        assert!(screen.contents_between(0, x, 0, x + 20).contains(name));
        assert!(screen
            .contents_between(1, x, 1, x + 20)
            .contains(first_line));
    }
    view.handle(&mut e, mouse(MouseEventKind::ScrollDown, 27, 3), size);
    assert_eq!(e.active_tab(), 0);
    let screen = rendered(&mut view, &mut e, size, true);
    assert!(screen.contents_between(1, 21, 1, 41).contains("middle003"));
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    view.handle(&mut e, mouse(down, 20, 1), size); // Divider
    assert_eq!(e.active_tab(), 0);
    view.handle(&mut e, mouse(down, 45, 1), size);
    view.handle(&mut e, mouse(up, 49, 1), size);
    assert_eq!(e.active_tab(), 2);
    assert!(e.take_system_copy().is_none());
    ctrl(&mut e, 'c');
    assert_eq!(e.take_system_copy().as_deref(), Some("한글"));
    typed(&mut e, "new");
    view.handle(&mut e, mouse(down, 27, 1), size);
    view.handle(&mut e, mouse(up, 27, 1), size);
    assert_eq!(
        (e.active_tab(), e.buffer.row(), e.buffer.column()),
        (1, 3, 1)
    );
    assert_eq!(e.buffer.text(), middle);
    ctrl(&mut e, 'l');
    assert_eq!(e.buffer.text(), "new tail");
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), "한글 tail");
}

#[test]
fn file_dividers_move_adjacent_panes_and_match_the_tab_and_source_hit_areas() {
    let dir = Scratch::new();
    let paths = ["a.txt", "b.txt", "c.txt"].map(|name| dir.path(name));
    let mut e = Editor::from_paths(Mode::Standard, paths.to_vec()).unwrap();
    e.split_open_files();
    let mut view = View::default();
    let size = (92, 12); // 30 columns per file, plus two dividers
    let down = MouseEventKind::Down(MouseButton::Left);
    let drag = MouseEventKind::Drag(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    let right = Event::Key(KeyEvent::new(
        KeyCode::Right,
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    ));
    let dividers = |view: &mut View, e: &mut Editor, width, first, second| {
        let screen = rendered(view, e, (width, size.1), false);
        for row in [0, 1] {
            for x in [first, second] {
                assert_eq!(screen.contents_between(row, x, row, x + 1), "│");
            }
        }
    };

    view.handle(&mut e, mouse(down, 30, 0), size);
    view.handle(&mut e, mouse(drag, 42, 2), size);
    dividers(&mut view, &mut e, 92, 42, 61);
    view.handle(
        &mut e,
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        size,
    );
    dividers(&mut view, &mut e, 92, 30, 61);
    view.handle(&mut e, mouse(down, 30, 2), size);
    view.handle(&mut e, mouse(up, 42, 1), size);
    view.handle(&mut e, mouse(down, 61, 1), size);
    view.handle(&mut e, mouse(up, 0, 1), size);
    dividers(&mut view, &mut e, 92, 42, 55); // middle file keeps 12 columns
    assert_eq!(e.active_tab(), 0);
    view.handle(&mut e, mouse(down, 56, 0), size);
    assert_eq!(e.active_tab(), 2);
    view.handle(&mut e, right, size); // last pane moves the divider on its left
    dividers(&mut view, &mut e, 92, 42, 56);
    view.handle(&mut e, mouse(down, 40, 2), size);
    view.handle(&mut e, mouse(up, 40, 2), size);
    assert_eq!(e.active_tab(), 0);
    dividers(&mut view, &mut e, 146, 72, 87);
    ctrl(&mut e, 'p');
    ctrl(&mut e, 'p');
    dividers(&mut view, &mut e, 92, 42, 56);
}

#[test]
fn mirror_divider_belongs_to_its_document_and_coexists_with_variables() {
    let mut e = editor("value = 42\ndebug", Mode::Standard);
    e.variables_right = true;
    let size = (90, 22);
    e.resize(size);
    let mut view = View::default();
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    ctrl(&mut e, '4');
    view.handle(&mut e, mouse(down, 44, 2), size);
    view.handle(&mut e, mouse(up, 24, 2), size);
    assert_eq!(e.buffer.split_side(), Some(Side::Right));
    assert!(e.buffer.selection().is_none());
    ctrl(&mut e, 'n');
    ctrl(&mut e, '4');
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(2, 44, 2, 45), "│");
    e.select_tab(0);
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(2, 24, 2, 25), "│");

    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    let screen = rendered(&mut view, &mut e, size, false);
    let row = screen.contents_between(2, 0, 2, 90);
    let mirror = row.chars().position(|ch| ch == '│').unwrap() as u16;
    assert!(mirror < 59);
    view.handle(&mut e, mouse(down, mirror, 2), size);
    view.handle(&mut e, mouse(up, 33, 2), size);
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(2, 33, 2, 34), "│");
    assert_eq!(screen.contents_between(2, 59, 2, 60), "│");
    assert!(screen.contents().contains("[Output]") && screen.contents().contains("Debug paused"));
}

#[test]
fn narrow_file_panes_keep_visible_files_in_place_when_focus_moves() {
    let dir = Scratch::new();
    let paths = ["a", "b", "c", "d"].map(|name| dir.path(name));
    let mut e = Editor::from_paths(Mode::Standard, paths.to_vec()).unwrap();
    let mut view = View::default();
    e.split_open_files();
    let narrow = (27, 7);
    e.select_tab(3);
    let screen = rendered(&mut view, &mut e, narrow, false);
    assert!(screen.contents_between(0, 0, 0, 13).contains("3 c"));
    assert!(screen.contents_between(0, 14, 0, 27).contains("4 d"));
    view.handle(
        &mut e,
        mouse(MouseEventKind::Down(MouseButton::Left), 1, 0),
        narrow,
    );
    assert_eq!(e.active_tab(), 2);
    let screen = rendered(&mut view, &mut e, narrow, false);
    assert!(screen.contents_between(0, 0, 0, 13).contains("3 c"));
    assert_eq!(screen.cursor_position(), (1, 3));
    for small in [(1, 3), (2, 1), (0, 0)] {
        view.draw(&mut Vec::new(), &mut e, small, false).unwrap();
    }
    let screen = rendered(&mut view, &mut e, (95, 10), false);
    for name in ["1 a", "2 b", "3 c", "4 d"] {
        assert!(screen.contents_between(0, 0, 0, 95).contains(name));
    }
    ctrl(&mut e, 'p');
    assert!(!e.file_panes);
    assert_eq!(e.active_tab(), 2);
}

#[test]
fn split_picker_keeps_dirty_text_and_opens_a_marked_group_atomically() {
    let dir = Scratch::new();
    let paths = ["a.tee", "b.tee", "c.tee"].map(|name| dir.path(name));
    for path in &paths {
        fs::write(path, "return 1").unwrap();
    }
    let mut e = Editor::from_paths(Mode::Standard, vec![paths[0].clone()]).unwrap();
    paste(&mut e, "// edited\n");
    ctrl(&mut e, 'p');
    key(&mut e, KeyCode::Esc);
    assert!(!e.file_panes && e.dirty());
    ctrl(&mut e, 'p');
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::Tab); // b.tee
    key(&mut e, KeyCode::Tab); // c.tee
    fs::remove_file(&paths[2]).unwrap();
    key(&mut e, KeyCode::Enter);
    assert!(matches!(e.panel, Panel::Browser(_)));
    assert_eq!(e.tabs().len(), 1);
    assert!(!e.file_panes);
    fs::write(&paths[2], "return 3").unwrap();
    key(&mut e, KeyCode::Enter);
    assert!(e.file_panes);
    assert_eq!((e.active_tab(), e.tabs().len()), (1, 3));
    assert_eq!(e.tabs()[0].buffer.text(), "// edited\nreturn 1");
    ctrl(&mut e, 'w');
    assert!(e.file_panes && e.file.path.as_ref() == Some(&paths[2]));
    ctrl(&mut e, 'w');
    assert!(!e.file_panes && e.dirty());
    ctrl(&mut e, 'w');
    assert!(matches!(e.panel, Panel::Confirm(_)));
    key(&mut e, KeyCode::Esc);
    assert_eq!(e.buffer.text(), "// edited\nreturn 1");
}

#[test]
fn completion_menu_fits_inside_the_focused_split() {
    let mut e = editor_for(
        Some("complete.tee"),
        "                  PRI\nreference\nreference",
        Mode::Standard,
    );
    ctrl(&mut e, 'n');
    e.select_tab(0);
    key(&mut e, KeyCode::End);
    ctrl(&mut e, '4');
    ctrl(&mut e, 'l');
    key(&mut e, KeyCode::Tab);
    assert!(e.completion.is_some());
    let mut view = View::default();
    let screen = rendered(&mut view, &mut e, (49, 9), false);
    assert!(screen
        .contents_between(0, 0, 0, 49)
        .contains("1 complete.tee"));
    for row in [2, 3] {
        assert!(screen.contents_between(row, 0, row, 24).contains("PRINT"));
        assert_eq!(screen.contents_between(row, 24, row, 25), "│");
        assert!(screen
            .contents_between(row, 25, row, 49)
            .contains("reference"));
    }
    let short = rendered(&mut view, &mut e, (49, 4), false);
    assert!(short.contents_between(0, 0, 0, 49).contains("2 [untitled]"));
    assert_eq!(short.cursor_position().0, 1);
}

#[test]
fn diff_cli_requires_two_paths_and_accepts_option_names_after_double_dash() {
    use crate::{args, Args, Files};
    use std::ffi::OsString;
    let parse = |values: &[&str]| args(values.iter().map(OsString::from));
    assert!(parse(&["--diff", "left"]).is_err());
    assert!(parse(&["--diff", "a", "b", "c"]).is_err());
    assert!(parse(&["--split", "--diff", "a", "b"]).is_err());
    assert!(matches!(
        parse(&["--vi", "--diff", "--", "--left", "right"]),
        Ok(Args::Edit { mode: Mode::ViNormal, files: Files::Diff([a, b]), runtime: crate::runtime::Selection::Auto, session: true }) if a == Path::new("--left") && b == Path::new("right")
    ));
}

#[test]
fn diff_uses_each_tabs_unsaved_text_and_restores_the_editing_selection() {
    let dir = Scratch::new();
    let paths = ["left.tee", "right.tee", "third.tee"].map(|name| dir.path(name));
    for path in &paths {
        fs::write(path, "same\ntail\n").unwrap();
    }
    let mut e = Editor::from_paths(Mode::Standard, paths.to_vec()).unwrap();
    e.select_tab(1);
    paste(&mut e, "right ");
    e.select_tab(0);
    paste(&mut e, "left ");
    modified(&mut e, KeyCode::Home, KeyModifiers::SHIFT);
    let selection = e.buffer.selection();
    let cursor = e.buffer.cursor();
    ctrl(&mut e, 'd');
    let diff = e.diff.as_ref().unwrap();
    assert_eq!(diff.right_tab, 1);
    let [left, right] = diff.rows[0]
        .lines(&e.buffer, &e.tabs()[1].buffer)
        .map(Option::unwrap);
    assert_eq!((left.text, right.text), ("left same", "right same"));
    key(&mut e, KeyCode::Tab);
    assert_eq!(e.diff.as_ref().unwrap().right_tab, 2);
    key(&mut e, KeyCode::BackTab);
    assert_eq!(e.diff.as_ref().unwrap().right_tab, 1);
    key(&mut e, KeyCode::End);
    paste(&mut e, "ignored");
    typed(&mut e, "x");
    ctrl(&mut e, 's');
    key(&mut e, KeyCode::Esc);
    assert_eq!(
        (e.active_tab(), e.buffer.cursor(), e.buffer.selection()),
        (0, cursor, selection)
    );
    assert!(e.diff.is_none());
    assert_eq!(fs::read_to_string(&paths[0]).unwrap(), "same\ntail\n");
    assert_eq!(fs::read_to_string(&paths[1]).unwrap(), "same\ntail\n");
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), "same\ntail\n");
    ctrl(&mut e, 'd');
    assert!(e.diff.as_ref().unwrap().rows[0].changed);
    key(&mut e, KeyCode::Tab);
    assert!(e.diff.as_ref().unwrap().changes.is_empty());
}

#[test]
fn diff_picker_recovers_from_a_missing_file_and_keeps_the_untitled_left_tab() {
    let dir = Scratch::new();
    let path = dir.path("오른쪽.tee");
    let mut e = Editor::new(ScriptFile::default(), Mode::ViNormal);
    ctrl(&mut e, 'd');
    prompt_value(&mut e, &path);
    assert!(matches!(&e.panel, Panel::Browser(b) if b.input.value == path.to_string_lossy()));
    assert!(e.diff.is_none() && e.tabs().len() == 1 && !path.exists());
    fs::write(&path, "right\n").unwrap();
    key(&mut e, KeyCode::Enter);
    assert_eq!(e.active_tab(), 0);
    assert!(e.file.path.is_none() && e.buffer.text().is_empty());
    assert_eq!(e.diff.as_ref().unwrap().right_tab, 1);
    assert_eq!(e.tabs()[1].file.path.as_ref(), Some(&path));
    key(&mut e, KeyCode::Esc);
    // A vi path command must also use the open buffer if the disk file has gone away.
    fs::remove_file(&path).unwrap();
    typed(&mut e, ":diff ");
    prompt_value(&mut e, &path);
    assert_eq!(e.diff.as_ref().unwrap().right_tab, 1);
    assert_eq!(e.tabs().len(), 2);
    assert!(Editor::from_diff_paths(Mode::Standard, [path.clone(), path]).is_err());
}

#[test]
fn split_diff_clips_each_side_and_renders_markers_without_color() {
    let dir = Scratch::new();
    let paths = ["원본.tee", "수정본.tee"].map(|name| dir.path(name));
    let long_line = format!("{}마지막", "0123456789".repeat(4));
    fs::write(&paths[0], format!("{long_line}\n한\tx\x1b\nkeep\n")).unwrap();
    fs::write(&paths[1], format!("{long_line}\nnew\nkeep\nbonus\n")).unwrap();
    let mut e = Editor::from_diff_paths(Mode::Standard, paths).unwrap();
    let mut view = View::default();
    let size = (48, 9);
    e.resize(size);
    let mut frame = Vec::new();
    view.draw(&mut frame, &mut e, size, false).unwrap();
    let mut terminal =
        vt100::Parser::new(size.1.try_into().unwrap(), size.0.try_into().unwrap(), 0);
    terminal.process(&frame);
    let screen = terminal.screen();
    let column = |row, start, end| screen.contents_between(row, start, row, end);
    assert!(column(0, 0, 23).ends_with("원본.tee"));
    assert!(column(0, 24, 48).ends_with("수정본.tee"));
    // vt100 reports U+FFFD through its callback, so check the escaped control in the output bytes.
    assert!(std::str::from_utf8(&frame).unwrap().contains("2 - 한  x�"));
    assert!(column(2, 0, 23).starts_with("2 - 한  x"));
    assert_eq!(column(2, 23, 24), "┃");
    assert_eq!(column(2, 24, 48).trim_end(), "2 + new");
    assert_eq!(column(4, 0, 23).trim(), "");
    assert_eq!(column(4, 24, 48).trim(), "4 + bonus");
    assert_eq!(screen.cell(2, 2).unwrap().fgcolor(), vt100::Color::Default);
    assert!(screen.hide_cursor());
    assert!(!column(1, 0, 48).contains("마지막"));
    modified(&mut e, KeyCode::Char('n'), KeyModifiers::ALT);
    let hidden = rendered(&mut view, &mut e, size, false);
    assert!(hidden.contents_between(2, 0, 2, 23).starts_with("-한"));
    assert_eq!(hidden.contents_between(2, 24, 2, 28), "+new");
    for _ in 0..12 {
        key(&mut e, KeyCode::Right);
    }
    frame.clear();
    view.draw(&mut frame, &mut e, size, true).unwrap();
    terminal.process(&frame);
    let screen = terminal.screen();
    for (start, end) in [(0, 23), (24, 48)] {
        assert!(screen
            .contents_between(1, start, 1, end)
            .trim_end()
            .ends_with("마지막"));
    }
    for size in [(8, 3), (2, 2), (1, 1), (0, 0)] {
        e.resize(size);
        view.draw(&mut Vec::new(), &mut e, size, true).unwrap();
    }
}

#[test]
fn switching_tabs_restores_a_scrolled_view_even_if_the_caret_is_off_screen() {
    fn top_line(view: &mut View, e: &mut Editor, size: (u16, u16)) -> String {
        let screen = rendered(view, e, size, false);
        let row = e.body_rows(size.1).start as u16;
        screen.contents_between(row, 0, row, size.0)
    }
    let lines = (0..35)
        .map(|i| format!("source row {i}\n"))
        .collect::<String>();
    let mut e = editor(&lines, Mode::Standard);
    ctrl(&mut e, 'n');
    e.select_tab(0);
    let mut view = View::default();
    let size = (32, 10);
    assert!(top_line(&mut view, &mut e, size).contains("source row 0"));
    view.handle(&mut e, mouse(MouseEventKind::ScrollDown, 5, 1), size);
    let scrolled = top_line(&mut view, &mut e, size);
    assert!(scrolled.contains("source row 3"));
    let send = |view: &mut View, e: &mut Editor, code, mods| {
        view.handle(e, Event::Key(KeyEvent::new(code, mods)), size);
    };
    send(&mut view, &mut e, KeyCode::Right, KeyModifiers::ALT);
    assert!(!top_line(&mut view, &mut e, size).contains("source row"));
    send(&mut view, &mut e, KeyCode::Left, KeyModifiers::ALT);
    assert_eq!(top_line(&mut view, &mut e, size), scrolled);
    send(&mut view, &mut e, KeyCode::Char('o'), KeyModifiers::CONTROL);
    assert!(top_line(&mut view, &mut e, size).contains("Open file"));
    send(&mut view, &mut e, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(top_line(&mut view, &mut e, size), scrolled);
    send(&mut view, &mut e, KeyCode::Char('d'), KeyModifiers::CONTROL);
    view.handle(&mut e, mouse(MouseEventKind::ScrollDown, 25, 1), size);
    send(&mut view, &mut e, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(top_line(&mut view, &mut e, size), scrolled);
}

#[test]
fn marked_files_open_together_only_after_the_whole_selection_can_be_read() {
    let dir = Scratch::new();
    let a = dir.path("a.tee");
    let b = dir.path("b.tee");
    let c = dir.path("c.tee");
    fs::write(&a, "first").unwrap();
    fs::write(&b, "second").unwrap();
    fs::write(&c, [0xff]).unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![a]).unwrap();
    typed(&mut e, "*");
    ctrl(&mut e, 'o');
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::Tab);
    key(&mut e, KeyCode::Tab);
    key(&mut e, KeyCode::Enter);
    assert!(matches!(&e.panel, Panel::Browser(_)) && e.message.contains("c.tee"));
    assert_eq!(e.tabs().len(), 1);
    fs::write(&c, "third").unwrap();
    key(&mut e, KeyCode::Enter);
    assert_eq!((e.tabs().len(), e.active_tab()), (3, 1));
    assert_eq!(e.buffer.text(), "second");
    assert_eq!(e.tabs()[0].buffer.text(), "*first");
    assert_eq!(e.tabs()[2].buffer.text(), "third");
}

#[test]
fn canceling_quit_preserves_all_dirty_tabs_and_save_as_respects_open_paths() {
    let dir = Scratch::new();
    let a = dir.path("a.tee");
    let b = dir.path("b.tee");
    let mut e = Editor::from_paths(Mode::Standard, vec![a.clone(), b.clone()]).unwrap();
    typed(&mut e, "A");
    modified(&mut e, KeyCode::Right, KeyModifiers::ALT);
    typed(&mut e, "B");
    key(&mut e, KeyCode::F(6));
    prompt_value(&mut e, &a);
    assert!(e.message.contains("another tab") && !a.exists());
    ctrl(&mut e, 'q');
    typed(&mut e, "d");
    assert_eq!(e.active_tab(), 0);
    key(&mut e, KeyCode::Esc);
    assert!(!e.quit && e.tabs().iter().all(|tab| tab.dirty()));
    ctrl(&mut e, 'q');
    typed(&mut e, "s");
    assert_eq!(e.active_tab(), 1);
    typed(&mut e, "d");
    assert!(e.quit && !b.exists());
    assert_eq!(fs::read_to_string(a).unwrap(), "A");
}

#[cfg(unix)]
#[test]
fn opening_aliases_of_a_new_or_existing_file_preserves_the_same_tab() {
    let dir = Scratch::new();
    let real = dir.path("real");
    fs::create_dir(&real).unwrap();
    let link = dir.path("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let path = real.join("draft.tee");
    let alias = link.join("draft.tee");
    let mut e = Editor::from_paths(Mode::ViNormal, vec![path.clone(), alias.clone()]).unwrap();
    assert_eq!(e.tabs().len(), 1);
    typed(&mut e, "idraft");
    key(&mut e, KeyCode::Esc);
    ctrl(&mut e, 's');
    fs::write(&path, "external").unwrap();
    ctrl(&mut e, 'n');
    ctrl(&mut e, 'o');
    prompt_value(&mut e, &alias);
    assert_eq!((e.tabs().len(), e.active_tab()), (2, 0));
    assert_eq!(e.buffer.text(), "draft");
    typed(&mut e, ":q!");
    key(&mut e, KeyCode::Enter);
    assert!(!e.quit && e.file.path.is_none());
}

#[test]
fn encoding_only_changes_are_pending_per_tab_until_a_successful_save() {
    let dir = Scratch::new();
    let source = dir.path("legacy.tee");
    let destination = dir.path("new.tee");
    let raw = b"// \xc7\xd1\xb1\xdb\r\nreturn 1";
    fs::write(&source, raw).unwrap();
    let mut e = Editor::new(ScriptFile::open(source.clone()).unwrap(), Mode::Standard);
    assert_eq!(e.file.encoding, Encoding::EucKr);
    assert_eq!(e.buffer.text(), "// 한글\r\nreturn 1");
    assert!(!e.dirty());
    ctrl(&mut e, 'a');
    let selection = e.buffer.selection();
    ctrl(&mut e, 'e');
    typed(&mut e, "3");
    assert_eq!(e.file.encoding, Encoding::Utf16Le);
    assert_eq!(e.buffer.selection(), selection);
    assert_eq!(e.buffer.revision, 0);
    assert!(e.dirty());
    ctrl(&mut e, 'n');
    assert_eq!(e.file.encoding, Encoding::Utf8);
    assert!(!e.dirty());
    e.select_tab(0);
    ctrl(&mut e, 'e');
    typed(&mut e, "5");
    assert!(!e.dirty());
    ctrl(&mut e, 'e');
    typed(&mut e, "1");
    // The same text in a different on-disk encoding is still an external edit.
    let other = Encoding::Utf8Bom
        .encode(e.buffer.text())
        .unwrap()
        .into_owned();
    fs::write(&source, &other).unwrap();
    ctrl(&mut e, 's');
    assert!(e.message.contains("changed on disk"), "{}", e.message);
    assert!(e.dirty());
    key(&mut e, KeyCode::F(6));
    prompt_value(&mut e, &destination);
    assert!(!e.dirty());
    assert_eq!(fs::read(source).unwrap(), other);
    assert_eq!(fs::read(destination).unwrap(), e.buffer.text().as_bytes());
}

#[test]
fn unencodable_edits_never_replace_the_saved_file_or_close_the_tab() {
    let dir = Scratch::new();
    let path = dir.path("legacy.txt");
    let bytes = b"\xc7\xd1\xb1\xdb";
    fs::write(&path, bytes).unwrap();
    let mut e = Editor::new(ScriptFile::open(path.clone()).unwrap(), Mode::ViNormal);
    typed(&mut e, "i");
    paste(&mut e, "😀");
    key(&mut e, KeyCode::Esc);
    typed(&mut e, ":wq");
    key(&mut e, KeyCode::Enter);
    assert!(e.message.contains("Cannot encode"), "{}", e.message);
    assert!(e.dirty() && !e.quit);
    assert!(e.buffer.text().contains("😀"));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    typed(&mut e, ":set fenc=utf-8");
    key(&mut e, KeyCode::Enter);
    ctrl(&mut e, 's');
    assert_eq!(fs::read_to_string(&path).unwrap(), e.buffer.text());
    assert!(!e.dirty());
}

#[test]
fn reinterpreting_ambiguous_bytes_changes_the_display_and_protects_edits() {
    let dir = Scratch::new();
    let path = dir.path("text.txt");
    let bytes = b"\xc2\xa1";
    fs::write(&path, bytes).unwrap();
    let mut e = Editor::new(ScriptFile::open(path.clone()).unwrap(), Mode::Standard);
    assert_eq!(e.buffer.text(), "¡");
    ctrl(&mut e, 'e');
    typed(&mut e, "r5");
    assert_eq!(e.buffer.text(), "징");
    assert_eq!(e.file.encoding, Encoding::EucKr);
    assert!(!e.dirty());
    ctrl(&mut e, 'e');
    typed(&mut e, "r4");
    assert!(e.message.contains("Cannot decode"));
    assert_eq!(e.file.encoding, Encoding::EucKr);
    key(&mut e, KeyCode::End);
    typed(&mut e, "!");
    ctrl(&mut e, 'e');
    typed(&mut e, "r1");
    assert!(e.dirty());
    assert_eq!(e.buffer.text(), "징!");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    ctrl(&mut e, 's');
    assert_eq!(fs::read(&path).unwrap(), b"\xc2\xa1!");
    assert!(!e.dirty());
}

#[test]
#[cfg(windows)]
fn windows_altgr_symbols_are_inserted_as_text() {
    let mut e = editor("", Mode::Standard);
    let mut view = View::default();
    for c in "{}@".chars() {
        let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL | KeyModifiers::ALT);
        view.handle(&mut e, Event::Key(key), (80, 24));
    }
    assert_eq!(e.buffer.text(), "{}@");
}

#[test]
fn key_release_does_not_insert_or_request_a_second_redraw() {
    let mut e = editor("", Mode::Standard);
    let mut view = View::default();
    let key = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
    view.handle(&mut e, Event::Key(key), (80, 24));
    let release = KeyEvent {
        kind: crossterm::event::KeyEventKind::Release,
        ..key
    };
    assert!(matches!(
        view.handle(&mut e, Event::Key(release), (80, 24)),
        Update::None
    ));
    assert_eq!(e.buffer.text(), "a");
}

#[test]
fn save_unicode_path_twice_and_reject_an_external_change() {
    let dir = Scratch::new();
    let path = dir.path("내 작업.tee");
    let mut file = ScriptFile::open(path.clone()).unwrap();
    let key = path_key(&path);
    file.save(path.clone(), "첫 줄\r\n").unwrap();
    assert_eq!(path_key(&path), key);
    file.save(path.clone(), "다음 줄\r\n").unwrap();
    assert_eq!(fs::read(&path).unwrap(), "다음 줄\r\n".as_bytes());
    fs::write(&path, "외부 변경").unwrap();
    assert!(file.save(path.clone(), "다른 내용").is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "외부 변경");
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
    let mut e = editor_for(
        Some("wide.tee"),
        "1234567한글\t👩‍💻\n\x1b]0;injected\x07\nPRI",
        Mode::Standard,
    );
    let mut view = View::default();
    let buffer = &mut e.buffer;
    buffer.go(buffer.text().len(), false);
    key(&mut e, KeyCode::Tab);
    for size in [(1, 1), (1, 3), (2, 4), (9, 5), (40, 8)] {
        let mut frame = Vec::new();
        view.draw(&mut frame, &mut e, size, true).unwrap();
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
fn toggling_comments_preserves_mixed_lines_selection_direction_and_history() {
    let source = "\t한글 = 1 // tail\r\n  // 설명\n \t\r\tPRINT(\"//\")\r\nkeep";
    let commented = "\t// 한글 = 1 // tail\r\n  // // 설명\n \t\r\t// PRINT(\"//\")\r\nkeep";
    for (mode, reverse) in [
        (Mode::Standard, false),
        (Mode::ViNormal, true),
        (Mode::ViInsert, false),
    ] {
        let mut e = editor(source, mode);
        let endpoints = |text: &str| {
            let start = text.find('글').unwrap();
            let end = text.find("keep").unwrap(); // column zero on the excluded line
            if reverse {
                (end, start)
            } else {
                (start, end)
            }
        };
        let (anchor, head) = endpoints(source);
        e.buffer.go(anchor, false);
        e.buffer.go(head, true);
        e.buffer.breakpoints.extend([1, 2, 4, 5]);
        ctrl(&mut e, '/');
        assert_eq!(e.buffer.text(), commented);
        assert_eq!(
            (e.buffer.selection_anchor(), e.buffer.cursor()),
            endpoints(commented)
        );
        ctrl(&mut e, '7');
        assert_eq!(e.buffer.text(), source);
        assert_eq!(
            (e.buffer.selection_anchor(), e.buffer.cursor()),
            (anchor, head)
        );
        ctrl(&mut e, 'z');
        assert_eq!(e.buffer.text(), commented);
        ctrl(&mut e, 'y');
        assert_eq!(e.buffer.text(), source);
        assert!(e.buffer.breakpoints.iter().copied().eq([1, 2, 4, 5]));
    }
}

#[test]
fn vi_comment_commands_only_change_leading_markers_and_skip_noop_edits() {
    let source = "  //already\r\n\tPRINT(\"//\")\n\t//\tkeep\n \t\nnext";
    let mut e = editor(source, Mode::ViNormal);
    let buffer = &mut e.buffer;
    buffer.go(buffer.start(4), true);
    for _ in 0..2 {
        typed(&mut e, ":comment");
        key(&mut e, KeyCode::Enter);
        assert_eq!(
            e.buffer.text(),
            "  //already\r\n\t// PRINT(\"//\")\n\t//\tkeep\n \t\nnext"
        );
        assert_eq!(e.buffer.revision, 1);
        assert_eq!(e.buffer.selection(), Some(0..e.buffer.start(4)));
    }
    for _ in 0..2 {
        typed(&mut e, ":uncomment");
        key(&mut e, KeyCode::Enter);
        assert_eq!(
            e.buffer.text(),
            "  already\r\n\tPRINT(\"//\")\n\t\tkeep\n \t\nnext"
        );
        assert_eq!(e.buffer.revision, 2);
        assert_eq!(e.buffer.selection(), Some(0..e.buffer.start(4)));
    }
}

#[test]
fn commenting_the_current_line_tracks_the_caret_and_keeps_empty_line_breakpoints() {
    let mut e = editor("\tPRINT(1)\n//", Mode::Standard);
    e.buffer.go(1, false);
    ctrl(&mut e, '_');
    assert_eq!(e.buffer.text(), "\t// PRINT(1)\n//");
    assert_eq!(e.buffer.cursor(), 4);
    assert!(e.buffer.selection().is_none());
    ctrl(&mut e, '/');
    assert_eq!(e.buffer.cursor(), 1);

    let buffer = &mut e.buffer;
    buffer.go(buffer.start(1) + 1, false); // inside the final // marker
    key(&mut e, KeyCode::F(9));
    ctrl(&mut e, '/');
    assert_eq!(e.buffer.text(), "\tPRINT(1)\n");
    assert_eq!(e.buffer.cursor(), e.buffer.start(1));
    assert!(e.buffer.breakpoints.contains(&2));
    let revision = e.buffer.revision;
    ctrl(&mut e, '/');
    assert_eq!(e.buffer.revision, revision);
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), "\tPRINT(1)\n//");
    assert_eq!(e.buffer.cursor(), e.buffer.start(1) + 1);
    assert!(e.buffer.breakpoints.contains(&2));
}

#[test]
fn newline_dedents_else_and_end_as_a_single_edit() {
    let mut e = editor_for(Some("indent.tee"), "if true then\n    else", Mode::Standard);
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

fn wait_execution(e: &mut Editor, ready: impl Fn(&Execution) -> bool) -> &Execution {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        e.poll_execution();
        let Some(run) = e.current_execution() else {
            panic!("expected execution panel")
        };
        if ready(run) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{}: {:?}",
            run.state.label(),
            run.output
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    e.current_execution().unwrap()
}

#[test]
fn run_executes_the_unsaved_buffer_in_a_fresh_engine() {
    let dir = Scratch::new();
    let path = dir.path("script.tee");
    fs::write(&path, "return 99").unwrap();
    let mut e = Editor::new(ScriptFile::open(path.clone()).unwrap(), Mode::Standard);
    ctrl(&mut e, 'a');
    paste(&mut e, "x=21\nPRINT(\"한글\")\nresult=x*2");
    key(&mut e, KeyCode::F(7));
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(run.state, State::Finished));
    assert_eq!(
        run.output.iter().map(String::as_str).collect::<Vec<_>>(),
        ["한글", "Result: 42"]
    );
    key(&mut e, KeyCode::Esc);
    assert!(e.file.dirty(e.buffer.text()));
    assert_eq!(fs::read_to_string(path).unwrap(), "return 99");
    ctrl(&mut e, 'a');
    paste(&mut e, "PRINT(x)");
    key(&mut e, KeyCode::F(7));
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(run.state, State::Failed(Some(_))));
}

#[test]
fn typing_does_not_resend_unchanged_output() {
    let mut e = editor("return 42", Mode::Standard);
    key(&mut e, KeyCode::F(7));
    wait_execution(&mut e, |r| !r.active());
    key(&mut e, KeyCode::Esc);
    e.message.clear();
    let mut view = View::default();
    let mut frame = Vec::new();
    let size = (80, 24);
    view.draw(&mut frame, &mut e, size, true).unwrap();
    assert!(String::from_utf8_lossy(&frame).contains("Result: 42"));
    let input = Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    view.handle(&mut e, input, size);
    frame.clear();
    view.draw_frame(&mut frame, &mut e, size, true, true)
        .unwrap();
    let output = String::from_utf8_lossy(&frame);
    assert!(output.contains("Ln 1  Col 2"));
    assert!(!output.contains("Result: 42"));
}

#[test]
fn finished_output_survives_editing_and_tab_switches_until_replaced_or_closed() {
    let mut e = editor("return 42", Mode::Standard);
    key(&mut e, KeyCode::F(7));
    wait_execution(&mut e, |r| !r.active());
    key(&mut e, KeyCode::Esc);
    assert!(e.focused_execution().is_none());
    ctrl(&mut e, 'a');
    system_paste(&mut e, "return 7");
    assert_eq!(e.buffer.text(), "return 7");
    ctrl(&mut e, 'f');
    assert_eq!(
        e.visible_execution().unwrap().output.back().unwrap(),
        "Result: 42"
    );
    key(&mut e, KeyCode::Esc);
    ctrl(&mut e, 'n');
    assert!(e.visible_execution().is_none());
    modified(&mut e, KeyCode::Left, KeyModifiers::ALT);
    assert!(e.focused_execution().is_none());
    assert_eq!(
        e.visible_execution().unwrap().output.back().unwrap(),
        "Result: 42"
    );
    modified(&mut e, KeyCode::Char('o'), KeyModifiers::ALT);
    assert!(e.focused_execution().is_some());
    key(&mut e, KeyCode::F(7));
    let run = wait_execution(&mut e, |r| !r.active());
    assert_eq!(run.output.iter().collect::<Vec<_>>(), ["Result: 7"]);
    key(&mut e, KeyCode::Esc);
    key(&mut e, KeyCode::F(12));
    assert!(e.visible_execution().is_none());
    assert_eq!(e.buffer.text(), "return 7");
}

#[test]
fn output_diagnostics_require_positions_and_preserve_the_source_path() {
    use crate::runtime::diagnostic_location;
    let shell = "[stderr] /tmp/경로: test.sh: line 9: missing: command not found";
    let at = diagnostic_location(shell, "run.sh").unwrap();
    assert_eq!(
        (at.source.as_str(), at.line, at.column),
        ("/tmp/경로: test.sh", 9, 0)
    );
    let frame = "[stderr]   File \"/tmp/테스트 x.py\", line 24, in run";
    let at = diagnostic_location(frame, "entry.py").unwrap();
    assert_eq!(
        (at.source.as_str(), at.line, at.column),
        ("/tmp/테스트 x.py", 24, 0)
    );
    let path = "/project: test/line line 2/helpers.tee";
    for message in [
        format!("[stderr] [THREAD ERROR] Runtime Error at {path} line 7:4: bad call"),
        format!("[MONITOR ERROR] Runtime Error at {path} line 7:4: bad call"),
        format!("[stderr] propertee2: {path}: load error at 7:4 - missing name"),
    ] {
        let at = diagnostic_location(&message, "main.tee").unwrap();
        assert_eq!((at.source.as_str(), at.line, at.column), (path, 7, 3));
    }
    for message in [
        "PRINT: Runtime Error at line 1:2: text",
        "[stderr] Runtime exited with status 1",
        "Runtime Error at line 0:1: invalid",
        "syntax error at 3:0 - invalid",
    ] {
        assert!(diagnostic_location(message, "main.tee").is_none());
    }
}

#[test]
fn output_ctrl_click_opens_wrapped_text_and_reuses_the_dirty_tab() {
    let dir = Scratch::new();
    let entry = dir.path("main.tee");
    let report = dir.path("한글 결과.JsOn");
    fs::write(&report, r#"{"answer":42}"#).unwrap();
    fs::write(
        &entry,
        format!(
            "PRINT(\"결과='{}'\")\nPRINT(\"notes.txt\")\nreturn 0",
            report.to_string_lossy().replace('\\', "\\\\")
        ),
    )
    .unwrap();
    fs::write(dir.path("notes.txt"), "note").unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![entry]).unwrap();
    key(&mut e, KeyCode::F(7));
    wait_execution(&mut e, |r| !r.active());
    let mut view = View::default();
    // Wrap immediately before the Korean filename and click its second cell.
    let size = (
        crate::buffer::display_width(&format!("결과='{}/", dir.0.display())) as u16,
        24,
    );
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.cell(13, 0).unwrap().contents(), "한");
    ctrl_click(&mut view, &mut e, size, 1, 13);
    assert_eq!(e.file.path.as_ref(), Some(&report));
    assert!(e.syntax.is_some());
    assert!(e.visible_execution().is_some() && e.focused_execution().is_none());
    assert!(e.source_location(e.active_tab()).is_none());
    key(&mut e, KeyCode::End);
    typed(&mut e, " ");
    let cursor = e.buffer.cursor();
    // A new tab bar reduces the height of the Output pane by one row.
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(15, 0, 15, 9), "notes.txt");
    ctrl_click(&mut view, &mut e, size, 2, 15);
    assert_eq!(e.buffer.text(), "note");
    assert!(e.syntax.is_none());
    rendered(&mut view, &mut e, size, false);
    ctrl_click(&mut view, &mut e, size, 2, 14);
    assert_eq!(e.tabs().len(), 3);
    assert_eq!(e.buffer.text(), "{\"answer\":42} ");
    assert_eq!(e.buffer.cursor(), cursor);
    assert!(e.dirty() && e.take_system_copy().is_none());
    ctrl(&mut e, 'w');
    assert!(matches!(e.panel, Panel::Confirm(_)));
}

#[test]
fn output_ctrl_click_rejects_missing_and_binary_files_and_ctrl_drag_still_copies() {
    let dir = Scratch::new();
    let entry = dir.path("main.tee");
    fs::write(
        &entry,
        "PRINT(\"missing.txt\")\nPRINT(\"binary.txt\")\nPRINT(\"real.log\")",
    )
    .unwrap();
    fs::write(dir.path("binary.txt"), b"a\0b").unwrap();
    fs::write(dir.path("real.log"), "ready").unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![entry]).unwrap();
    key(&mut e, KeyCode::F(7));
    wait_execution(&mut e, |r| !r.active());
    let mut view = View::default();
    let size = (80, 24);
    rendered(&mut view, &mut e, size, false);
    for (row, name) in [(12, "missing.txt"), (13, "binary.txt")] {
        ctrl_click(&mut view, &mut e, size, 2, row);
        assert!(e.message.contains(name), "{}", e.message);
        assert_eq!(e.tabs().len(), 1);
    }
    let down = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: 14,
        modifiers: KeyModifiers::CONTROL,
    };
    view.handle(&mut e, Event::Mouse(down), size);
    let copied = view.handle(
        &mut e,
        mouse(MouseEventKind::Up(MouseButton::Left), 7, 14),
        size,
    );
    assert!(matches!(copied, Update::Copy {text, image: None, ..} if text == "real.log"));
    assert_eq!(e.tabs().len(), 1);
}

#[test]
fn output_error_click_uses_the_wrapped_logical_line_and_keeps_drag_copy() {
    let dir = Scratch::new();
    let entry = dir.path("main.tee");
    let module = dir.path("math.tee");
    fs::write(&entry, "import math as m\nreturn m::inc(1)").unwrap();
    fs::write(&module, "function inc(n) do\n  FAIL(\"bad input\")\nend").unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![entry]).unwrap();
    key(&mut e, KeyCode::F(7));
    let run = wait_execution(&mut e, |r| !r.active());
    assert_eq!(run.location().unwrap().line, 2);
    let mut view = View::default();
    let size = (36, 24);
    rendered(&mut view, &mut e, size, false);
    let run = e.visible_execution().unwrap();
    assert!(run.output.rows > 1 && run.output.len() == 1);
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    view.handle(&mut e, mouse(down, 0, 12), size);
    view.handle(
        &mut e,
        mouse(MouseEventKind::Drag(MouseButton::Left), 6, 12),
        size,
    );
    let copied = view.handle(&mut e, mouse(up, 6, 12), size);
    assert!(matches!(copied, Update::Copy { text, .. } if text == "Runtime"));
    assert_eq!(e.tabs().len(), 1);

    // The second visual row has no error prefix of its own.
    view.handle(&mut e, mouse(down, 5, 13), size);
    assert_eq!(e.tabs().len(), 1);
    view.handle(&mut e, mouse(up, 5, 13), size);
    assert_eq!(e.file.path.as_deref(), Some(path_key(&module).as_path()));
    assert_eq!((e.buffer.row(), e.buffer.column()), (1, 2));
    assert!(e.visible_execution().is_some() && e.focused_execution().is_none());
    let screen = rendered(&mut view, &mut e, size, false);
    assert!(screen.contents().contains("2 !  FAIL"));
    assert!(screen.cell(2, 5).unwrap().underline());
    assert!(!screen.cell(3, 5).unwrap().underline());
    modified(&mut e, KeyCode::Char('o'), KeyModifiers::ALT);
    paste(&mut e, "ignored");
    assert!(!e.dirty());
    key(&mut e, KeyCode::Esc);
    typed(&mut e, "x");
    assert!(e.dirty() && e.source_location(1).is_none());
    assert!(e.visible_execution().is_some());
    key(&mut e, KeyCode::F(12));
    assert!(e.visible_execution().is_none());
    e.select_tab(0);
    assert!(e.visible_execution().is_none());
}

#[test]
fn output_error_click_revisits_unsaved_entry_and_ignores_ordinary_output() {
    let mut e = editor_for(Some("untitled.tee"), "", Mode::Standard);
    paste(&mut e, "PRINT(\"ordinary line 9:9\")\nFAIL(\"oops\")");
    key(&mut e, KeyCode::F(7));
    wait_execution(&mut e, |r| !r.active());
    key(&mut e, KeyCode::Esc);
    modified(&mut e, KeyCode::Home, KeyModifiers::CONTROL);
    let mut view = View::default();
    let size = (240, 24);
    rendered(&mut view, &mut e, size, true);
    for row in [12, 13] {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            view.handle(&mut e, mouse(kind, 4, row), size);
        }
        assert_eq!(e.buffer.row(), (row - 12) as usize);
    }
    assert_eq!(e.tabs().len(), 1);
    assert!(e.focused_execution().is_none());
    assert!(e.dirty());
    let screen = rendered(&mut view, &mut e, size, true);
    if !crossterm::style::Colored::ansi_color_disabled() {
        assert_eq!(screen.cell(1, 3).unwrap().bgcolor(), vt100::Color::Idx(1));
    }
}

#[test]
fn output_error_click_follows_each_diagnostic_instead_of_the_last_failure() {
    let mut e = editor(
        "onerror failure do\n  FAIL(\"handler\")\nend\nFAIL(\"main\")",
        Mode::Standard,
    );
    key(&mut e, KeyCode::F(7));
    let run = wait_execution(&mut e, |r| !r.active());
    assert_eq!(run.output.len(), 2, "{:?}", run.output);
    let mut view = View::default();
    let size = (120, 24);
    rendered(&mut view, &mut e, size, false);
    for (row, line, column) in [(13, 2, 2), (12, 4, 0)] {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            view.handle(&mut e, mouse(kind, 1, row), size);
        }
        assert_eq!((e.buffer.row() + 1, e.buffer.column()), (line, column));
        assert_eq!(e.source_location(0).unwrap().0.line as usize, line);
    }
}

#[test]
fn output_error_click_reuses_dirty_tabs_and_handles_missing_targets() {
    let dir = Scratch::new();
    let entry = dir.path("main.tee");
    let module = dir.path("my module.tee");
    fs::write(&entry, "return 1").unwrap();
    fs::write(&module, "first\n한글x").unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![entry, module]).unwrap();
    e.select_tab(1);
    key(&mut e, KeyCode::End);
    typed(&mut e, " unsaved");
    e.select_tab(0);
    key(&mut e, KeyCode::F(7));
    wait_execution(&mut e, |r| !r.active());
    let jump = |e: &mut Editor, diagnostic: &str| {
        let entry = &e.current_execution().unwrap().entry;
        let at = crate::runtime::diagnostic_location(diagnostic, entry).unwrap();
        e.follow_output_error(at);
    };
    jump(&mut e, "Runtime Error at missing.tee line 1:1: bad");
    assert!(e.message.contains("missing.tee"));
    assert_eq!((e.active_tab(), e.tabs().len()), (0, 2));
    jump(
        &mut e,
        "[stderr] propertee2: my module.tee: syntax error at 2:3 - test",
    );
    assert_eq!((e.active_tab(), e.tabs().len()), (1, 2));
    assert_eq!(e.buffer.text(), "first unsaved\n한글x");
    assert_eq!(e.buffer.cursor(), e.buffer.text().find('x').unwrap());
    // The module keeps the entry's output and error marker across a tab move.
    assert!(e.move_active_tab(0));
    assert_eq!(e.source_location(0).unwrap().0.line, 2);
    assert!(e.visible_execution().is_some());
    jump(
        &mut e,
        "Runtime error: Runtime Error at line 1:1: back to entry",
    );
    assert_eq!(e.active_tab(), 1);
    assert!(e.tabs()[0].dirty());
}

#[test]
fn editing_after_an_error_keeps_the_diagnostic_without_marking_changed_source() {
    let mut e = editor("x = 1\nFAIL(\"old error\")", Mode::Standard);
    key(&mut e, KeyCode::F(7));
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(run.state, State::Failed(Some(_))));
    assert!(e.execution_for_source().is_some());
    let mut view = View::default();
    let size = (80, 18);
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    view.handle(&mut e, mouse(down, 0, 0), size);
    view.handle(&mut e, mouse(up, 0, 0), size);
    assert!(e.focused_execution().is_none());
    typed(&mut e, "//");
    assert!(e.buffer.text().starts_with("//"));
    assert!(e.execution_for_source().is_none());
    let screen = rendered(&mut view, &mut e, size, false).contents();
    assert!(screen.contains("[Output]") && screen.contains("Run failed"));
    assert!(screen.contains("old error"));
    view.handle(&mut e, mouse(down, 0, 8), size); // output title
    view.handle(&mut e, mouse(up, 0, 8), size);
    assert!(e.focused_execution().is_some());
    key(&mut e, KeyCode::F(12));
    assert!(e.execution.is_none());
}

#[cfg(unix)]
#[test]
fn external_run_requests_logs_and_result_only_when_supported() {
    use crate::execution::Kind;
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new();
    let runtime = dir.path("propertee2");
    let runs = dir.path("runs");
    let script = dir.path("entry.tee");
    let source = "PRINT(\"log\")\nreturn 42";
    for (supported, result_only, expected) in [
        (true, false, vec!["log", "Result: 42"]),
        (false, false, vec!["log"]),
        (true, true, vec!["42"]),
    ] {
        let option = if supported {
            "--show-result"
        } else {
            "--other"
        };
        fs::write(
            &runtime,
            format!(
                r#"#!/bin/sh
if [ "$1" = "--help" ]; then echo '  {option}  available option'; exit; fi
cd "$2" || exit 1
echo run >> runs
case "$3" in
    --result-only) echo 42 ;;
    --show-result) echo log; echo 'Result: 42' ;;
    *) echo log ;;
esac
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        // macOS can spend tens of seconds validating a newly created executable.
        // Finish that first launch before measuring the runtime's option probe.
        #[cfg(target_os = "macos")]
        assert!(std::process::Command::new(&runtime)
            .arg("--help")
            .output()
            .unwrap()
            .status
            .success());
        fs::write(&runs, "").unwrap();
        let mut e = editor(source, Mode::Standard);
        e.execution = Some(Box::new(
            Execution::start(
                Language::ProperTee,
                Kind::Run,
                source,
                Some(&script),
                Default::default(),
                Options {
                    result_only,
                    ..Options::default()
                },
                Some(&runtime),
            )
            .unwrap(),
        ));
        let run = wait_execution(&mut e, |r| !r.active());
        assert!(matches!(run.state, State::Finished));
        assert_eq!(run.output.iter().collect::<Vec<_>>(), expected);
        assert_eq!(fs::read_to_string(&runs).unwrap(), "run\n");
    }
}

fn result_only_session(source: &str, kind: crate::execution::Kind) -> Box<Execution> {
    let mut e = editor(source, Mode::Standard);
    let options = Options {
        result_only: true,
        ..Options::default()
    };
    e.execution = Some(Box::new(
        Execution::start(
            Language::ProperTee,
            kind,
            source,
            None,
            Default::default(),
            options,
            None,
        )
        .unwrap(),
    ));
    loop {
        let run = wait_execution(&mut e, |r| {
            !r.active() || matches!(r.state, State::Paused(_))
        });
        if let State::Paused(pause) = &run.state {
            assert_eq!(
                pause.at.source, run.entry,
                "stepping must only show user code"
            );
            key(&mut e, KeyCode::F(10));
        } else {
            return e.execution.take().unwrap();
        }
    }
}

#[test]
fn nested_monitor_progress_belongs_to_its_worker_and_leaves_result_json_intact() {
    let script = r#"
function owner() do
    multi inner do
        thread copy: PROGRESS(7)
    monitor 20
        PROGRESS("inner monitor")
    end
end
PROGRESS("outer")
multi jobs do
    thread copy: owner()
end
return 12"#;
    let run = result_only_session(script, crate::execution::Kind::Run);
    assert!(matches!(run.state, State::Finished), "{:?}", run.output);
    assert_eq!(run.output.iter().collect::<Vec<_>>(), ["12"]);
    assert_eq!(run.progress.main.as_deref(), Some("outer"));
    assert_eq!(run.progress.workers.len(), 2);
    for worker in &run.progress.workers {
        assert_eq!(worker.key, "copy");
        assert!(worker.ended);
        assert_eq!(
            worker.message,
            if worker.id == 2 { "inner monitor" } else { "7" }
        );
    }
}

#[test]
fn cancelling_progress_leaves_the_last_values_without_an_idle_poll_timer() {
    let mut e = editor(
        "function worker() do PROGRESS(23) SLEEP(60000) end\nmulti jobs do thread one: worker() end",
        Mode::Standard,
    );
    key(&mut e, KeyCode::F(7));
    let run = wait_execution(&mut e, |r| !r.progress.workers.is_empty() || !r.active());
    assert!(run.progress.main.is_none());
    assert!(!run.progress.workers[0].ended);
    ctrl(&mut e, 'c');
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(run.state, State::Stopped));
    assert!(run.progress.workers[0].ended);
    assert_eq!(run.progress.workers[0].message, "23");
    assert_eq!(e.poll_interval(), None);
}

#[test]
fn result_only_uses_script_results_even_when_debugging_a_trailing_expression() {
    use crate::execution::Kind;
    for kind in [Kind::Run, Kind::Debug] {
        for (source, expected) in [
            ("result = 10\nif true then\nreturn null\nend\n23", "null"),
            ("result = [1, 2]\nPRINT(\"hidden\")\n23", "[1,2]"),
            ("PRINT(\"hidden\")", "{}"),
        ] {
            let run = result_only_session(source, kind);
            assert!(matches!(run.state, State::Finished), "{:?}", run.output);
            assert_eq!(run.output.iter().collect::<Vec<_>>(), [expected]);
        }
    }
    let large = format!("\"{}\"", "가".repeat(3000));
    let run = result_only_session(&format!("return {large}"), Kind::Run);
    assert_eq!(run.output.back(), Some(&large));
}

#[test]
fn result_only_keeps_diagnostics_and_the_error_handlers_return_value() {
    use crate::execution::Kind;
    for kind in [Kind::Run, Kind::Debug] {
        let run = result_only_session(
            "onerror do\nPRINT(\"hidden\")\nreturn \"recovered\"\nend\nFAIL(\"oops\")",
            kind,
        );
        assert!(matches!(run.state, State::Failed(Some(_))));
        assert_eq!(run.output.len(), 2, "{:?}", run.output);
        assert!(run.output[0].starts_with("[stderr]") && run.output[0].contains("oops"));
        assert_eq!(run.output[1], "\"recovered\"");

        let huge = format!("{}.0", "9".repeat(310));
        let run = result_only_session(&format!("return [1, {huge}]"), kind);
        assert!(matches!(run.state, State::Failed(_)));
        assert_eq!(run.output.len(), 1);
        assert!(
            run.output[0].starts_with("[stderr]") && run.output[0].contains("Infinity at result.2")
        );
    }
}

#[test]
fn line_numbers_toggle_across_split_panes_without_shifting_mouse_selection() {
    let mut e = editor("alpha\nbeta", Mode::Standard);
    let mut view = View::default();
    let size = (49, 8);
    ctrl(&mut e, '4');
    let screen = rendered(&mut view, &mut e, size, false);
    for x in [0, 25] {
        assert_eq!(screen.contents_between(0, x, 0, x + 8), "1  alpha");
    }
    modified(&mut e, KeyCode::Char('n'), KeyModifiers::ALT);
    let screen = rendered(&mut view, &mut e, size, false);
    for x in [0, 25] {
        assert_eq!(screen.contents_between(0, x, 0, x + 5), "alpha");
    }
    view.handle(
        &mut e,
        mouse(MouseEventKind::Down(MouseButton::Left), 26, 0),
        size,
    );
    view.handle(
        &mut e,
        mouse(MouseEventKind::Up(MouseButton::Left), 29, 0),
        size,
    );
    assert_eq!(&e.buffer.text()[e.buffer.selection().unwrap()], "lph");
    e.buffer.breakpoints.insert(2);
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(1, 25, 1, 31), "* beta");
    modified(&mut e, KeyCode::Char('n'), KeyModifiers::ALT);
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(1, 25, 1, 32), "2* beta");
}

#[test]
fn editor_wrap_tracks_wide_graphemes_tabs_mouse_selection_and_physical_lines() {
    let original = "abcdefgh한e\u{301}\tz\r\nnext";
    let mut e = editor(original, Mode::Standard);
    let mut view = View::default();
    let size = (12, 8); // Nine cells after the gutter. The wide glyph needs two.
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(1, 0, 1, 7), "2  next");
    modified(&mut e, KeyCode::Char('w'), KeyModifiers::ALT);
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(0, 0, 0, 12), "1  abcdefgh");
    assert_eq!(screen.contents_between(1, 0, 1, 12), "   한e\u{301} z");
    assert_eq!(screen.contents_between(2, 0, 2, 7), "2  next");

    view.handle(
        &mut e,
        mouse(MouseEventKind::Down(MouseButton::Left), 9, 0),
        size,
    );
    view.handle(
        &mut e,
        mouse(MouseEventKind::Up(MouseButton::Left), 6, 1),
        size,
    );
    assert_eq!(
        &e.buffer.text()[e.buffer.selection().unwrap()],
        "gh한e\u{301}"
    );
    assert_eq!(
        rendered(&mut view, &mut e, size, false).cursor_position(),
        (1, 6)
    );
    assert_eq!(e.buffer.text(), original);
    assert!(!e.dirty());
    typed(&mut e, "X");
    assert_eq!(e.buffer.text(), "abcdefX\tz\r\nnext");
    assert!(rendered(&mut view, &mut e, size, false)
        .contents_between(0, 0, 0, 12)
        .ends_with('z'));
    ctrl(&mut e, 'z');
    assert_eq!(e.buffer.text(), original);
    modified(&mut e, KeyCode::Char('w'), KeyModifiers::ALT);
    key(&mut e, KeyCode::Home);
    assert_eq!(
        rendered(&mut view, &mut e, size, false).contents_between(1, 0, 1, 7),
        "2  next"
    );
}

#[test]
fn wrapped_split_views_reflow_scroll_and_navigate_with_their_own_widths() {
    let mut e = editor(
        "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz",
        Mode::ViNormal,
    );
    typed(&mut e, ":set wrap");
    key(&mut e, KeyCode::Enter);
    ctrl(&mut e, '4');
    let mut view = View::default();
    let size = (27, 6); // Two 13-cell panes, each with ten text cells.
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(1, 3, 1, 13), "ABCDEFGHIJ");
    assert_eq!(screen.contents_between(1, 17, 1, 27), "ABCDEFGHIJ");
    let down = Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    view.handle(&mut e, down, size);
    assert_eq!(e.buffer.cursor(), 10);
    view.handle(&mut e, mouse(MouseEventKind::ScrollDown, 3, 1), size);
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(0, 3, 0, 13), "UVWXYZabcd");
    assert_eq!(screen.cursor_position(), (1, 17));

    let screen = rendered(&mut view, &mut e, (35, 6), false);
    assert_eq!(screen.contents_between(1, 21, 1, 35), "EFGHIJKLMNOPQR");
    typed(&mut e, "2");
    view.handle(
        &mut e,
        Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        (35, 6),
    );
    assert_eq!(e.buffer.cursor(), 38);
    // Switching wrap off keeps the logical position and original long line.
    typed(&mut e, ":set nowrap");
    key(&mut e, KeyCode::Enter);
    assert!(!e.wrap_source);
    assert_eq!(e.buffer.cursor(), 38);
}

#[test]
fn vi_line_number_setting_applies_to_new_tabs() {
    let mut e = editor("alpha", Mode::ViNormal);
    typed(&mut e, ":set nonumber");
    key(&mut e, KeyCode::Enter);
    ctrl(&mut e, 'n');
    assert!(!e.show_line_numbers);
    typed(&mut e, ":set number");
    key(&mut e, KeyCode::Enter);
    assert!(e.show_line_numbers);
}

#[test]
fn held_drag_scrolls_only_its_wrapped_split_and_stops_inside_or_on_cancel() {
    use std::time::{Duration, Instant};
    let mut e = editor(&"0123456789".repeat(30), Mode::Standard);
    e.wrap_source = true;
    ctrl(&mut e, '4');
    let mut view = View::default();
    let size = (27, 7); // Five display rows, ten text cells per split.
    let down = MouseEventKind::Down(MouseButton::Left);
    let drag = MouseEventKind::Drag(MouseButton::Left);
    view.handle(&mut e, mouse(down, 17, 1), size);
    assert!(view.poll_interval(None).is_none());
    view.handle(&mut e, mouse(drag, 17, 6), size);
    let now = Instant::now() + Duration::from_secs(1);
    assert!(view.tick_selection(&mut e, size, now));
    assert!(view.tick_selection(&mut e, size, now + Duration::from_secs(1)));
    assert_eq!(e.buffer.selection(), Some(10..60));
    assert_eq!(e.buffer.view_on(Side::Left).viewport.wrap_offset, 0);
    view.handle(&mut e, mouse(drag, 17, 2), size);
    assert!(view.poll_interval(None).is_none());
    view.handle(&mut e, mouse(drag, 17, 0), size);
    assert!(view.tick_selection(&mut e, size, now));
    assert!(view.tick_selection(&mut e, size, now + Duration::from_secs(1)));
    assert_eq!(e.buffer.selection(), Some(0..10));
    assert!(!view.tick_selection(&mut e, size, now + Duration::from_secs(2)));
    assert!(view.poll_interval(None).is_none());
    view.handle(&mut e, mouse(drag, 17, 4), size);
    view.handle(&mut e, Event::Key(KeyEvent::from(KeyCode::Esc)), size);
    assert!(view.poll_interval(None).is_none());
    assert!(e.buffer.selection().is_none());
}

#[test]
fn shift_click_after_drag_extends_shrinks_and_crosses_the_original_anchor() {
    let size = (32, 8);
    for mode in [Mode::Standard, Mode::ViNormal, Mode::ViInsert] {
        let mut e = editor("0123456789", mode);
        e.show_line_numbers = false;
        let mut view = View::default();
        for (kind, x) in [
            (MouseEventKind::Down(MouseButton::Left), 4),
            (MouseEventKind::Drag(MouseButton::Left), 6),
            (MouseEventKind::Up(MouseButton::Left), 6),
        ] {
            view.handle(&mut e, mouse(kind, x, 0), size);
        }
        for (x, expected) in [(9, "45678"), (5, "4"), (1, "123"), (2, "23")] {
            click_with(&mut view, &mut e, size, x, 0, KeyModifiers::SHIFT);
            assert_eq!(e.buffer.selection_anchor(), 4);
            assert_eq!(&e.buffer.text()[e.buffer.edit_range()], expected);
            assert!(e.take_system_copy().is_none());
        }
        ctrl(&mut e, 'c');
        assert_eq!(e.take_system_copy().as_deref(), Some("23"));
        click_with(&mut view, &mut e, size, 8, 0, KeyModifiers::NONE);
        assert_eq!(e.buffer.cursor(), 8);
        assert!(e.buffer.selection().is_none());
    }
}

#[test]
fn a_shift_release_without_a_press_only_extends_an_existing_selection() {
    let size = (40, 9);
    let mut e = editor("before\nmiddle\nafter", Mode::Standard);
    e.show_line_numbers = false;
    let mut view = View::default();
    let release = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: 3,
        row: 2,
        modifiers: KeyModifiers::SHIFT,
    });
    view.handle(&mut e, release.clone(), size);
    assert_eq!(e.buffer.cursor(), 0);
    view.handle(
        &mut e,
        mouse(MouseEventKind::Down(MouseButton::Left), 2, 0),
        size,
    );
    view.handle(
        &mut e,
        mouse(MouseEventKind::Up(MouseButton::Left), 4, 0),
        size,
    );
    view.handle(&mut e, release, size);
    assert_eq!(&e.buffer.text()[e.buffer.edit_range()], "fore\nmiddle\naft");
    assert!(view.poll_interval(None).is_none());
    assert!(e.take_system_copy().is_none());
}

#[test]
fn shift_click_in_wrapped_gutter_extends_a_released_backward_drag_to_line_start() {
    let size = (16, 9);
    let text = "before\r\n한e\u{301}0123456789ABC\r\ntail";
    let mut e = editor(text, Mode::Standard);
    e.wrap_source = true;
    let mut view = View::default();
    view.handle(
        &mut e,
        mouse(MouseEventKind::Down(MouseButton::Left), 8, 3),
        size,
    );
    view.handle(
        &mut e,
        mouse(MouseEventKind::Drag(MouseButton::Left), 4, 3),
        size,
    );
    view.handle(
        &mut e,
        mouse(MouseEventKind::Up(MouseButton::Left), 4, 3),
        size,
    );
    assert_eq!(&text[e.buffer.edit_range()], "ail");
    click_with(&mut view, &mut e, size, 0, 2, KeyModifiers::SHIFT);
    assert_eq!(e.buffer.selection(), Some(e.buffer.start(1)..text.len()));
    assert!(rendered(&mut view, &mut e, size, true)
        .cell(1, 3)
        .unwrap()
        .inverse());
}

#[test]
fn upward_drag_into_line_numbers_keeps_the_first_character_visible_and_copied() {
    let size = (16, 9);
    let source = "before\r\n한e\u{301}0123456789ABC\r\ntail";
    for mode in [Mode::Standard, Mode::ViNormal] {
        for wrapped in [false, true] {
            let mut e = editor(source, mode);
            e.wrap_source = wrapped;
            let mut view = View::default();
            let tail = if wrapped { 3 } else { 2 };
            view.handle(
                &mut e,
                mouse(MouseEventKind::Down(MouseButton::Left), 8, tail),
                size,
            );
            // In wrap mode the pointer is beside the continuation of line 2.
            for kind in [
                MouseEventKind::Drag(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                view.handle(&mut e, mouse(kind, 0, tail - 1), size);
                let screen = rendered(&mut view, &mut e, size, true);
                assert_eq!(e.buffer.cursor(), e.buffer.start(1));
                assert!(screen.cell(1, 3).unwrap().inverse());
                assert!(screen.hide_cursor());
            }
            assert!(e.take_system_copy().is_none());
            ctrl(&mut e, 'c');
            assert_eq!(
                e.take_system_copy().as_deref(),
                Some("한e\u{301}0123456789ABC\r\ntail")
            );
            view.handle(
                &mut e,
                mouse(MouseEventKind::Down(MouseButton::Left), 3, 1),
                size,
            );
            assert!(!rendered(&mut view, &mut e, size, true).hide_cursor());
        }
    }
}

#[test]
fn mouse_selection_tracks_both_scroll_offsets_and_the_line_number_gutter() {
    let mut e = editor(&"0123456789abcdef\n".repeat(24), Mode::Standard);
    let mut view = View::default();
    let size = (12, 7); // Five source rows, four gutter cells, eight text cells.
    let buffer = &mut e.buffer;
    buffer.go(buffer.end(8), false);
    view.draw(&mut std::io::sink(), &mut e, size, false)
        .unwrap();
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    view.handle(&mut e, mouse(down, 5, 1), size);
    let anchor = e.buffer.start(5) + 10;
    assert_eq!(e.buffer.cursor(), anchor);
    view.draw(&mut std::io::sink(), &mut e, size, false)
        .unwrap();
    view.handle(&mut e, mouse(MouseEventKind::ScrollDown, 5, 1), size);
    view.handle(&mut e, mouse(up, 5, 1), size);
    let head = e.buffer.start(8) + 10;
    assert_eq!(e.buffer.selection(), Some(anchor..head));

    // A plain wheel scroll preserves the selection. A gutter click uses the
    // displayed row even when the caret is now outside the viewport.
    view.handle(&mut e, mouse(MouseEventKind::ScrollDown, 5, 1), size);
    assert_eq!(e.buffer.selection(), Some(anchor..head));
    view.draw(&mut std::io::sink(), &mut e, size, false)
        .unwrap();
    view.handle(&mut e, mouse(down, 1, 0), size);
    view.handle(&mut e, mouse(up, 1, 0), size);
    assert_eq!(e.buffer.cursor(), e.buffer.start(10));
    assert_eq!(e.buffer.selection(), None);

    let narrow = (7, 7); // The line-number gutter disappears.
    view.draw(&mut std::io::sink(), &mut e, narrow, false)
        .unwrap();
    view.handle(&mut e, mouse(down, 2, 0), narrow);
    assert_eq!(e.buffer.cursor(), e.buffer.start(10) + 2);
}

#[test]
fn vi_mouse_selection_uses_the_end_of_line_and_cancels_pending_counts() {
    let mut e = editor("hello\nlast", Mode::ViNormal);
    let mut view = View::default();
    let size = (32, 8);
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    typed(&mut e, "3");
    view.handle(&mut e, mouse(down, 25, 0), size);
    assert_eq!(e.buffer.cursor(), 4); // A vi block caret stays on the last letter.
    view.handle(&mut e, mouse(up, 4, 0), size);
    assert_eq!(e.buffer.selection(), Some(1..5));
    typed(&mut e, "x");
    assert_eq!(e.buffer.text(), "h\nlast");
    typed(&mut e, "u");
    typed(&mut e, "3");
    view.handle(&mut e, mouse(down, 4, 0), size);
    view.handle(&mut e, mouse(up, 4, 0), size);
    typed(&mut e, "x");
    assert_eq!(e.buffer.text(), "hllo\nlast");

    view.handle(&mut e, mouse(down, 5, 0), size);
    view.handle(&mut e, mouse(up, 5, 1), size);
    key(&mut e, KeyCode::Esc);
    assert_eq!(e.buffer.selection(), None);
    assert_eq!(e.buffer.row(), 1);
}

#[test]
fn variable_tab_and_side_title_move_the_same_paused_inspector_between_views() {
    let mut e = editor("value=42\nPRINT(value + 1)\ndebug", Mode::Standard);
    let mut view = View::default();
    let size = (90, 22);
    e.resize(size);
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |run| matches!(run.state, State::Paused(_)));
    key(&mut e, KeyCode::F(8));
    wait_execution(
        &mut e,
        |run| matches!(&run.state, State::Paused(p) if p.reason == "debug"),
    );
    let cursor = e.buffer.cursor();
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(e.variables_width(90), 0);
    assert_eq!(
        screen.contents_between(10, 0, 10, 29),
        " Output  Terminal [Variables]"
    );
    let variables = screen.contents_between(11, 0, 19, 90);
    assert!(variables.contains("value = 42") && !variables.lines().any(|s| s.trim() == "43"));

    // Double-clicking the status beside the tabs should not move Variables.
    for _ in 0..2 {
        click_with(&mut view, &mut e, size, 40, 10, KeyModifiers::NONE);
    }
    assert!(!e.variables_right);

    click_with(&mut view, &mut e, size, 2, 10, KeyModifiers::NONE);
    let screen = rendered(&mut view, &mut e, size, false);
    assert!(screen
        .contents_between(10, 0, 10, 29)
        .starts_with("[Output]"));
    let output = screen.contents_between(11, 0, 19, 90);
    assert_eq!(output.trim(), "43");

    click_with(&mut view, &mut e, size, 20, 10, KeyModifiers::NONE);
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(11, 0, 19, 90), variables);
    click_with(&mut view, &mut e, size, 20, 10, KeyModifiers::NONE);
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(e.variables_width(90), 30);
    assert!(screen
        .contents_between(0, 60, 0, 90)
        .starts_with("Variables"));
    assert!((1..10).any(|row| screen
        .contents_between(row, 60, row, 90)
        .contains("value = 42")));
    assert!(!screen.contents_between(10, 0, 10, 29).contains("Variables"));
    assert_eq!(screen.contents_between(11, 0, 19, 90), output);

    for _ in 0..2 {
        click_with(&mut view, &mut e, size, 62, 0, KeyModifiers::NONE);
    }
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(e.variables_width(90), 0);
    assert_eq!(screen.contents_between(11, 0, 19, 90), variables);
    assert!(e.focused_execution().unwrap().pane == DebugPane::Variables);
    assert_eq!(e.buffer.cursor(), cursor);
    assert!(e.buffer.selection().is_none() && e.take_system_copy().is_none());
}

#[test]
fn bottom_variables_keep_their_scroll_and_copy_range_when_switching_tabs() {
    let mut e = editor("debug", Mode::Standard);
    let size = (75, 14);
    e.resize(size);
    let mut view = View::default();
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |run| matches!(run.state, State::Paused(_)));
    let State::Paused(pause) = &mut e.current_execution_mut().unwrap().state else {
        unreachable!()
    };
    pause.inspector = (0..20).map(|n| format!("한글 {n}")).collect();

    view.handle(&mut e, mouse(MouseEventKind::ScrollDown, 1, 7), size);
    key(&mut e, KeyCode::Tab);
    assert!(e.focused_execution().unwrap().pane == DebugPane::Output);
    key(&mut e, KeyCode::Tab);
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(7, 0, 7, 75), "한글 3");
    view.handle(
        &mut e,
        mouse(MouseEventKind::Down(MouseButton::Left), 0, 7),
        size,
    );
    view.handle(
        &mut e,
        mouse(MouseEventKind::Drag(MouseButton::Left), 5, 7),
        size,
    );
    let screen = rendered(&mut view, &mut e, size, false);
    assert!(screen.cell(7, 0).unwrap().inverse());
    let copied = view.handle(
        &mut e,
        mouse(MouseEventKind::Up(MouseButton::Left), 5, 7),
        size,
    );
    assert!(matches!(copied, Update::Copy {pane: "Variables", text, ..} if text == "한글 3"));
}

#[test]
fn narrow_bottom_tabs_keep_their_displayed_mouse_targets() {
    let mut e = editor("debug", Mode::Standard);
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |run| matches!(run.state, State::Paused(_)));
    let mut view = View::default();
    for (width, output, variables) in [(9, "[O]", "[V]"), (17, "[Out]", "[Vars]")] {
        let size = (width, 14);
        e.resize(size);
        click_with(&mut view, &mut e, size, 1, 6, KeyModifiers::NONE);
        let screen = rendered(&mut view, &mut e, size, false);
        assert!(screen.contents_between(6, 0, 6, width).starts_with(output));
        click_with(&mut view, &mut e, size, width - 2, 6, KeyModifiers::NONE);
        let screen = rendered(&mut view, &mut e, size, false);
        assert!(screen.contents_between(6, 0, 6, width).ends_with(variables));
    }
}

#[test]
fn paused_debugger_keeps_variables_beside_source_and_output_below() {
    let mut e = editor(
        "value = 42\nloop i in [1..20] infinite do\nPRINT(i)\nend\ndebug",
        Mode::Standard,
    );
    e.variables_right = true;
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    key(&mut e, KeyCode::F(8));
    wait_execution(
        &mut e,
        |r| matches!(&r.state, State::Paused(p) if p.reason == "debug"),
    );

    let mut view = View::default();
    let size = (90, 22);
    let screen = rendered(&mut view, &mut e, size, false);
    assert!(screen.contents_between(0, 0, 0, 59).contains("value = 42"));
    assert_eq!(screen.contents_between(0, 59, 0, 60), "│");
    assert!(screen.contents_between(0, 60, 0, 90).contains("Variables"));
    assert!((1..10).any(|y| screen.contents_between(y, 60, y, 90).contains("value = 42")));
    modified(&mut e, KeyCode::Char('n'), KeyModifiers::ALT);
    let hidden = rendered(&mut view, &mut e, size, false);
    assert_eq!(hidden.contents_between(4, 0, 4, 7), " >debug");
    let header = screen.contents_between(10, 0, 10, 90);
    assert!(header.starts_with("[Output]") && header.contains("Debug paused"));
    assert_eq!(screen.contents_between(19, 0, 19, 90).trim(), "20");

    view.handle(&mut e, mouse(MouseEventKind::ScrollUp, 86, 16), size);
    key(&mut e, KeyCode::Tab);
    let screen = rendered(&mut view, &mut e, size, false);
    assert_eq!(screen.contents_between(19, 0, 19, 90).trim(), "17");
    assert!(screen.contents_between(0, 60, 0, 90).contains("Variables"));

    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| !r.active());
    let screen = rendered(&mut view, &mut e, size, false);
    assert!(!screen.contents_between(0, 60, 0, 90).contains("Variables"));
    assert!(screen.contents().contains("Debug finished"));
}

#[test]
fn debugger_divider_resizes_both_panes_and_preserves_the_chosen_width() {
    let mut e = editor("value = 42\ndebug", Mode::Standard);
    e.variables_right = true;
    let size = (90, 22);
    e.resize(size);
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    let mut view = View::default();
    let down = MouseEventKind::Down(MouseButton::Left);
    let drag = MouseEventKind::Drag(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    let divider = |view: &mut View, e: &mut Editor, size, x| {
        let screen = rendered(view, e, size, false);
        assert_eq!(screen.contents_between(0, x, 0, x + 1), "│");
        let title = screen.contents_between(10, 0, 10, size.0);
        if size.0 >= 30 {
            assert!(title.starts_with("[Output]") && title.contains("Debug paused"));
        } else {
            assert!(title.starts_with("[Out] Term"));
        }
    };

    view.handle(&mut e, mouse(down, 59, 3), size);
    view.handle(&mut e, mouse(drag, 36, 3), size);
    divider(&mut view, &mut e, size, 36);
    view.handle(
        &mut e,
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        size,
    );
    divider(&mut view, &mut e, size, 59);
    divider(&mut view, &mut e, (60, 22), 39); // restored automatic one-third width

    view.handle(&mut e, mouse(down, 59, 3), size);
    view.handle(&mut e, mouse(up, 70, 3), size);
    divider(&mut view, &mut e, size, 70);
    modified(
        &mut e,
        KeyCode::Left,
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    );
    divider(&mut view, &mut e, size, 69);
    modified(
        &mut e,
        KeyCode::Right,
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    );
    divider(&mut view, &mut e, size, 70);
    divider(&mut view, &mut e, (18, 22), 6); // clamp while narrow, then restore
    divider(&mut view, &mut e, size, 70);
    assert_eq!(e.buffer.cursor(), 0);
    assert!(e.buffer.selection().is_none());
    key(&mut e, KeyCode::F(12));
    wait_execution(&mut e, |r| !r.active());
    assert!(!rendered(&mut view, &mut e, size, false)
        .contents()
        .contains("Variables"));
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    divider(&mut view, &mut e, size, 70);
}

#[test]
fn variable_selection_tracks_panned_graphemes_and_scrolled_rows() {
    let mut e = editor(
        "a=1\nb=2\nname = \"한e\u{301}끝\"\nx=3\ny=4\nz=5\ndebug",
        Mode::Standard,
    );
    e.variables_right = true;
    let size = (75, 14);
    let mut view = View::default();
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    key(&mut e, KeyCode::F(8));
    wait_execution(
        &mut e,
        |r| matches!(&r.state, State::Paused(p) if p.reason == "debug"),
    );
    let run = e.execution.as_mut().unwrap();
    let rows = run.variables().to_vec();
    let index = rows.iter().position(|line| line.contains("한")).unwrap();
    let line = &rows[index];
    let byte = line.find('한').unwrap();
    let left = crate::buffer::display_width(&line[..byte]);
    run.variables_left = left;
    run.variables_scroll = index - 1;
    let first = run.first_row(DebugPane::Variables, 5);
    assert!(first > 0);
    let y = (1 + index - first) as u16;
    let x = size.0 - e.variables_width(usize::from(size.0)) as u16;
    let cursor = e.buffer.cursor();
    let down = MouseEventKind::Down(MouseButton::Left);
    let drag = MouseEventKind::Drag(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    let screen = rendered(&mut view, &mut e, size, false);
    assert!(screen
        .contents_between(y, x, y, size.0)
        .starts_with("한e\u{301}끝"));
    view.handle(&mut e, mouse(down, x + 2, y), size);
    view.handle(&mut e, mouse(drag, x + 1, y), size);
    let screen = rendered(&mut view, &mut e, size, false);
    assert!(screen.cell(y, x).unwrap().inverse());
    assert!(matches!(view.handle(&mut e, mouse(up, x + 1, y), size),
        Update::Copy {text, pane: "Variables", image: None} if text == "한e\u{301}"));

    view.handle(&mut e, mouse(down, x, y), size);
    view.handle(&mut e, mouse(drag, x, y + 1), size);
    let end = crate::buffer::grapheme_at_column(&rows[index + 1], left).start;
    let expected = format!("{}\n{}", &line[byte..], &rows[index + 1][..end]);
    let copy = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(matches!(view.handle(&mut e, copy, size),
        Update::Copy {text, pane: "Variables", image: None} if text == expected));
    assert_eq!(cursor, e.buffer.cursor());
    assert!(matches!(
        e.execution.as_ref().unwrap().state,
        State::Paused(_)
    ));
}

#[test]
fn variables_drag_reaches_both_ends_and_stops_before_the_next_lines_first_character() {
    use std::time::{Duration, Instant};
    let mut e = editor("debug", Mode::Standard);
    e.variables_right = true;
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    let line = format!("{}한e\u{301}끝", "0123456789".repeat(9));
    let run = e.execution.as_mut().unwrap();
    let State::Paused(pause) = &mut run.state else {
        unreachable!()
    };
    pause.inspector = vec![line.clone(), "다음".into()].into();

    let mut view = View::default();
    let size = (75, 14);
    let x = size.0 - e.variables_width(usize::from(size.0)) as u16;
    let right = size.0 - 1;
    let down = MouseEventKind::Down(MouseButton::Left);
    let drag = MouseEventKind::Drag(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    let first = 1;
    let second = first + 1;
    for (start, end) in [(x, right), (right, x)] {
        view.handle(&mut e, mouse(down, start, first), size);
        view.handle(&mut e, mouse(drag, end, first), size);
        let mut now = Instant::now() + Duration::from_secs(1);
        assert!(view.tick_selection(&mut e, size, now));
        for _ in 0..line.len() {
            now += Duration::from_millis(100);
            if !view.tick_selection(&mut e, size, now) {
                break;
            }
        }
        assert!(view.poll_interval(None).is_none());
        let screen = rendered(&mut view, &mut e, size, false);
        let visible = screen.contents_between(first, x, first, size.0);
        if end == right {
            assert!(visible.ends_with("끝"));
            assert!(screen.cell(first, right - 1).unwrap().inverse());
        } else {
            assert!(visible.starts_with("0123456789"));
            assert!(screen.cell(first, x).unwrap().inverse());
        }
        assert!(matches!(view.handle(&mut e, mouse(up, end, first), size),
            Update::Copy {text, pane: "Variables", ..} if text == line));
    }

    for (from, to) in [(first, second), (second, first)] {
        view.handle(&mut e, mouse(down, x, from), size);
        view.handle(&mut e, mouse(drag, x, to), size);
        let screen = rendered(&mut view, &mut e, size, false);
        assert!(!screen.cell(second, x).unwrap().inverse());
        assert!(matches!(view.handle(&mut e, mouse(up, x, to), size),
            Update::Copy {text, pane: "Variables", ..} if text == format!("{line}\n")));
    }
}

#[test]
fn wheel_scrolls_paused_variables_from_the_top() {
    let mut script = (1..=20)
        .map(|n| format!("v{n} = {n}\n"))
        .collect::<String>();
    script.push_str("debug\nreturn v20");
    let mut e = editor(&script, Mode::Standard);
    e.variables_right = true;
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    key(&mut e, KeyCode::F(8));
    let run = wait_execution(
        &mut e,
        |r| matches!(&r.state, State::Paused(p) if p.reason == "debug"),
    );
    assert!(run.pane == DebugPane::Variables);
    assert!(run.variables().len() > 10);
    let mut view = View::default();
    let size = (64, 14);
    let cursor = e.buffer.cursor();
    for (kind, expected) in [
        (MouseEventKind::ScrollUp, 0),
        (MouseEventKind::ScrollDown, 3),
        (MouseEventKind::ScrollDown, 6),
        (MouseEventKind::ScrollUp, 3),
    ] {
        view.handle(&mut e, mouse(kind, 59, 3), size);
        assert!(e
            .execution
            .as_ref()
            .is_some_and(|run| run.first_row(DebugPane::Variables, 5) == expected));
        assert_eq!(e.buffer.cursor(), cursor);
    }

    typed(&mut e, "ev1");
    view.handle(&mut e, mouse(MouseEventKind::ScrollDown, 59, 3), size);
    assert_eq!(e.visible_execution().unwrap().variables_scroll, 6);
    view.handle(&mut e, mouse(MouseEventKind::ScrollUp, 59, 3), size);
    assert!(matches!(&e.panel, Panel::Prompt(_, input) if input.value == "v1"));
    key(&mut e, KeyCode::Esc);

    // Holding the pointer beyond Variables scrolls this pane even over Output.
    let lines = e.execution.as_ref().unwrap().variables().to_vec();
    let x = size.0 - e.variables_width(usize::from(size.0)) as u16;
    view.handle(
        &mut e,
        mouse(MouseEventKind::Down(MouseButton::Left), x, 1),
        size,
    );
    view.handle(
        &mut e,
        mouse(MouseEventKind::Drag(MouseButton::Left), x + 19, 10),
        size,
    );
    let now = std::time::Instant::now() + std::time::Duration::from_secs(1);
    assert!(view.tick_selection(&mut e, size, now));
    let copy = view.handle(
        &mut e,
        mouse(MouseEventKind::Up(MouseButton::Left), x + 19, 10),
        size,
    );
    assert!(
        matches!(copy, Update::Copy {pane: "Variables", text, ..} if text == lines[3..=8].join("\n"))
    );
    assert_eq!(e.buffer.cursor(), cursor);
}

#[test]
fn tabs_keep_their_own_debugger_and_drain_background_execution_output() {
    let dir = Scratch::new();
    let a = dir.path("pause.tee");
    let b = dir.path("print.tee");
    fs::write(&a, "x=1\ndebug\nPRINT(x)").unwrap();
    fs::write(&b, "loop i in [1..350] do\n    PRINT(i)\nend\nreturn 350").unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![a]).unwrap();
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |run| matches!(run.state, State::Paused(_)));
    key(&mut e, KeyCode::F(8));
    wait_execution(
        &mut e,
        |run| matches!(&run.state, State::Paused(p) if p.reason == "debug"),
    );
    ctrl(&mut e, 'o');
    prompt_value(&mut e, &b);
    assert!(e.execution.is_none());
    key(&mut e, KeyCode::F(7));
    modified(&mut e, KeyCode::Left, KeyModifiers::ALT);
    assert!(matches!(&e.execution.as_ref().unwrap().state, State::Paused(p) if p.at.line == 2));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while e.tabs()[1].execution.as_ref().unwrap().active() {
        e.poll_execution();
        assert!(
            std::time::Instant::now() < deadline,
            "background execution stalled"
        );
        std::thread::yield_now();
    }
    let other = e.tabs()[1].execution.as_ref().unwrap();
    assert_eq!(other.output.len(), 351);
    assert_eq!(other.output.back().unwrap(), "Result: 350");
    key(&mut e, KeyCode::F(8));
    let run = wait_execution(&mut e, |r| !r.active());
    assert_eq!(run.output.front().unwrap(), "1");
}

#[test]
fn debugger_steps_into_over_and_out_with_live_breakpoints_and_scopes() {
    let source = "x=4\nfunction twice(n) do\n    doubled=n*2\n    return doubled\nend\nresult=twice(x)\nPRINT(result)";
    let mut e = editor(source, Mode::ViNormal);
    typed(&mut e, ":debug");
    key(&mut e, KeyCode::Enter);
    let run = wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    assert!(matches!(&run.state, State::Paused(p) if p.reason == "entry" && p.at.line == 1));
    assert_eq!(e.buffer.row(), 0);
    for _ in 0..5 {
        key(&mut e, KeyCode::Down);
    }
    key(&mut e, KeyCode::F(9));
    key(&mut e, KeyCode::F(8));
    let run = wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    assert!(matches!(&run.state, State::Paused(p) if p.reason == "breakpoint" && p.at.line == 6));
    key(&mut e, KeyCode::F(11));
    let run = wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    let State::Paused(p) = &run.state else {
        unreachable!()
    };
    assert_eq!(p.at.line, 3);
    assert!(p.inspector.iter().any(|v| v.trim() == "n = 4"));
    assert!(p.inspector.iter().any(|v| v.trim() == "x = 4"));
    assert!(p
        .inspector
        .iter()
        .any(|v| v.trim_start().starts_with("twice  ")));
    key(&mut e, KeyCode::F(10));
    let run = wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    assert!(
        matches!(&run.state, State::Paused(p) if p.at.line == 4 && p.inspector.iter().any(|v| v.trim() == "doubled = 8"))
    );
    modified(&mut e, KeyCode::F(11), KeyModifiers::SHIFT);
    let run = wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    assert!(
        matches!(&run.state, State::Paused(p) if p.at.line == 7 && p.inspector.iter().any(|v| v == "twice returned 8"))
    );
    key(&mut e, KeyCode::Tab);
    assert!(e
        .execution
        .as_ref()
        .is_some_and(|r| r.pane == DebugPane::Output));
    typed(&mut e, "c");
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(run.state, State::Finished));
    assert!(run.output.iter().any(|s| s == "8"));
}

#[test]
fn finished_runs_retain_globals_without_replaying_the_script_or_polling_while_idle() {
    for key_number in [7, 8] {
        let mut e = editor("x = 15\nPRINT(\"once\")\nresult = x * 2", Mode::Standard);
        e.variables_right = true;
        key(&mut e, KeyCode::F(key_number));
        if key_number == 8 {
            wait_execution(&mut e, |run| matches!(run.state, State::Paused(_)));
            typed(&mut e, "c");
        }
        let run = wait_execution(&mut e, |run| !run.active());
        assert!(run.can_evaluate());
        assert!(e.poll_interval().is_none());
        key(&mut e, KeyCode::Tab);
        let run = wait_execution(&mut e, |run| !run.needs_poll());
        assert!(run.variables().iter().any(|v| v.trim() == "result = 30"));
        assert!(e.variables_width(90) > 0);
        key(&mut e, KeyCode::Tab);
        assert!(e.focused_execution().unwrap().pane == DebugPane::Output);
        assert!(e.variables_width(90) > 0);
        key(&mut e, KeyCode::Esc);
        assert_eq!(e.variables_width(90), 0);
        modified(&mut e, KeyCode::Char('o'), KeyModifiers::ALT);
        typed(&mut e, "e");
        for (input, expected) in [
            ("x + )", "Eval error:"),
            ("x = 3", "=> OK"),
            ("x + result", "=> 33"),
        ] {
            paste(&mut e, input);
            key(&mut e, KeyCode::Enter);
            assert!(e.poll_interval().is_some());
            let run = wait_execution(&mut e, |r| !r.needs_poll());
            assert!(matches!(run.state, State::Finished));
            assert!(
                run.output.back().unwrap().starts_with(expected),
                "{:?}",
                run.output
            );
            assert_eq!(run.output.iter().filter(|s| *s == "once").count(), 1);
        }
        assert!(e.poll_interval().is_none());
        key(&mut e, KeyCode::F(12));
        assert!(e.current_execution().is_none());
        assert!(matches!(e.panel, Panel::Editing));
    }
}

#[test]
fn failed_and_stopped_scripts_do_not_expose_a_previous_sessions_variables() {
    let mut e = editor("x = 123", Mode::Standard);
    key(&mut e, KeyCode::F(7));
    assert!(wait_execution(&mut e, |run| !run.active()).can_evaluate());
    key(&mut e, KeyCode::Esc);
    ctrl(&mut e, 'a');
    paste(&mut e, "FAIL(\"stop\")");
    key(&mut e, KeyCode::F(7));
    let run = wait_execution(&mut e, |run| !run.active());
    assert!(matches!(run.state, State::Failed(_)) && !run.can_evaluate());
    typed(&mut e, "e");
    assert!(matches!(e.panel, Panel::Editing));
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |run| matches!(run.state, State::Paused(_)));
    key(&mut e, KeyCode::F(12));
    let run = wait_execution(&mut e, |run| !run.active());
    assert!(matches!(run.state, State::Stopped) && !run.can_evaluate());
}

#[test]
fn evaluate_at_a_breakpoint_uses_live_scope_and_keeps_debug_controls_out_of_input() {
    let source = "x=3\nfunction twice(n) do\n    return n*2\nend\nPRINT(twice(4))";
    let mut e = editor(source, Mode::ViNormal);
    e.buffer.breakpoints.insert(3);
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    typed(&mut e, "c");
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    typed(&mut e, "e::x + n");
    let mut view = View::default();
    let screen = rendered(&mut view, &mut e, (96, 24), true).contents();
    for expected in [
        "Evaluate: ::x + n",
        "line 3:5 (breakpoint)",
        "Variables",
        "n = 4",
    ] {
        assert!(screen.contains(expected), "{screen}");
    }
    key(&mut e, KeyCode::Enter);
    let run = wait_execution(&mut e, |r| !r.evaluating);
    assert_eq!(run.output[0], "> ::x + n");
    assert_eq!(run.output[1], "=> 7");
    typed(&mut e, "x + n");
    key(&mut e, KeyCode::Enter);
    let run = wait_execution(&mut e, |r| !r.evaluating);
    assert!(run.output.back().unwrap().starts_with("Eval error:"));

    paste(&mut e, "n = 8");
    key(&mut e, KeyCode::Up);
    key(&mut e, KeyCode::Up);
    assert!(matches!(&e.panel, Panel::Prompt(_, input) if input.value == "::x + n"));
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::Enter);
    let run = wait_execution(&mut e, |r| !r.evaluating);
    assert!(run.variables().iter().any(|line| line.trim() == "n = 8"));
    assert!(matches!(&run.state, State::Paused(p) if p.reason == "breakpoint" && p.at.line == 3));
    typed(&mut e, "n = 100");
    key(&mut e, KeyCode::Esc);
    assert!(matches!(e.panel, Panel::Editing));
    assert_eq!(e.buffer.text(), source);
    typed(&mut e, "c");
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(run.state, State::Finished));
    assert!(run.output.iter().any(|s| s == "16"));
}

#[test]
fn evaluate_can_be_stopped_while_the_debugger_is_busy() {
    let mut e = editor("PRINT(123)", Mode::Standard);
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    typed(&mut e, "e");
    paste(&mut e, r#"PRINT("evaluating"); SLEEP(60000)"#);
    key(&mut e, KeyCode::Enter);
    wait_execution(&mut e, |r| r.output.iter().any(|s| s == "evaluating"));
    key(&mut e, KeyCode::F(12));
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(run.state, State::Stopped));
    assert!(!run.output.iter().any(|s| s == "123"));
    assert!(matches!(e.panel, Panel::Editing));
}

#[test]
fn evaluate_leaves_a_stopped_worker_and_follows_the_next_break() {
    let source =
        "function work() do\n    debug\nend\nmulti jobs do\n    thread w: work()\nend\ndebug";
    let mut e = editor(source, Mode::Standard);
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    typed(&mut e, "c");
    wait_execution(
        &mut e,
        |r| matches!(&r.state, State::Paused(p) if p.thread == "work"),
    );
    typed(&mut e, "e");
    paste(&mut e, r#"STOP_THREAD("w"); SLEEP(1)"#);
    key(&mut e, KeyCode::Enter);
    let run = wait_execution(
        &mut e,
        |r| matches!(&r.state, State::Paused(p) if p.at.line == 7),
    );
    assert!(!run.evaluating);
    assert!(matches!(e.panel, Panel::Editing));
    assert_eq!(e.buffer.row(), 6);
    typed(&mut e, "c");
    assert!(matches!(
        wait_execution(&mut e, |r| !r.active()).state,
        State::Finished
    ));
}

#[test]
fn step_into_opens_the_module_and_keeps_the_entry_session_until_step_out() {
    let dir = Scratch::new();
    let entry = dir.path("main.tee");
    let module = dir.path("module/test.tee");
    fs::create_dir(dir.path("module")).unwrap();
    let function = "function hello(n) do\n    next = n + 1\n    return next\nend";
    fs::write(&module, function).unwrap();
    let mut e = Editor::new(ScriptFile::open(entry.clone()).unwrap(), Mode::Standard);
    let source = "import module.test as test\na = test::hello(4)\nb = test::hello(a)\nPRINT(b)";
    paste(&mut e, source);
    let pause = |e: &mut Editor| {
        let run = wait_execution(e, |r| !r.active() || matches!(r.state, State::Paused(_)));
        assert!(matches!(run.state, State::Paused(_)), "{:?}", run.output);
    };
    key(&mut e, KeyCode::F(8));
    pause(&mut e);
    key(&mut e, KeyCode::F(11));
    pause(&mut e);
    assert_eq!(e.active_tab(), 1);
    assert_eq!(e.file.path.as_ref().unwrap(), &path_key(&module));
    assert_eq!((e.buffer.row(), e.buffer.column()), (1, 4));
    let screen = rendered(&mut View::default(), &mut e, (140, 24), true).contents();
    for text in ["2 >    next = n + 1", "Variables", "n = 4", "Debug paused"] {
        assert!(screen.contains(text), "{screen}");
    }
    assert!(e.source_location(0).is_none());
    paste(&mut e, "must not edit while paused");
    assert_eq!(e.buffer.text(), function);
    key(&mut e, KeyCode::F(9));
    key(&mut e, KeyCode::Tab);
    assert!(e.focused_execution().unwrap().pane == DebugPane::Output);
    key(&mut e, KeyCode::F(10));
    pause(&mut e);
    assert_eq!((e.active_tab(), e.buffer.row()), (1, 2));
    modified(&mut e, KeyCode::F(11), KeyModifiers::SHIFT);
    pause(&mut e);
    assert_eq!((e.active_tab(), e.buffer.row()), (0, 2));
    assert!(e.buffer.breakpoints.is_empty());
    assert_eq!(e.buffer.text(), source);
    typed(&mut e, "s");
    pause(&mut e);
    assert_eq!((e.tabs().len(), e.active_tab(), e.buffer.row()), (2, 1, 1));
    assert!(e.buffer.breakpoints.contains(&2));
    typed(&mut e, "c");
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(run.output.iter().any(|s| s == "6"));
    assert_eq!(e.active_tab(), 0);
    assert!(!entry.exists());
    e.select_tab(1);
    assert!(e.visible_execution().is_none());
}

#[test]
fn stepping_does_not_replace_unsaved_module_edits_or_switch_background_tabs() {
    let dir = Scratch::new();
    let entry = dir.path("main.tee");
    let module = dir.path("math.tee");
    fs::write(&entry, "import math as m\nx = m::inc(1)\nPRINT(x)").unwrap();
    fs::write(&module, "function inc(n) do\n    return n + 1\nend").unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![entry, module]).unwrap();
    e.select_tab(1);
    paste(&mut e, "// local edit\n");
    e.select_tab(0);
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    key(&mut e, KeyCode::F(11));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    assert_eq!(e.active_tab(), 0);
    assert!(e.message.contains("unsaved changes"));
    assert!(e.source_location(0).is_none());
    typed(&mut e, "o");
    e.select_tab(1);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !matches!(
        e.tabs()[0].execution.as_ref().unwrap().state,
        State::Paused(_)
    ) {
        assert!(std::time::Instant::now() < deadline);
        e.poll_execution();
        std::thread::yield_now();
    }
    assert_eq!(e.active_tab(), 1);
    assert!(e.buffer.text().starts_with("// local edit\n"));
    assert!(e.current_execution().is_none());
}

#[test]
fn moving_either_debug_tab_keeps_the_module_connected_to_its_entry() {
    let dir = Scratch::new();
    let entry = dir.path("main.tee");
    let module = dir.path("math.tee");
    fs::write(&entry, "import math as m\nPRINT(m::inc(1))").unwrap();
    fs::write(&module, "function inc(n) do\n    return n + 1\nend").unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![entry.clone(), module]).unwrap();
    for command in [KeyCode::F(8), KeyCode::F(11)] {
        key(&mut e, command);
        wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    }
    assert_eq!(e.active_tab(), 1);
    assert!(e.move_active_tab(0));
    assert_eq!(e.source_location(0).unwrap().0.line, 2);
    assert!(e.focused_execution().is_some());
    e.select_tab(1);
    assert!(e.move_active_tab(0));
    e.select_tab(1);
    assert!(e.focused_execution().is_some());
    typed(&mut e, "c");
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(run.output.iter().any(|s| s == "2"));
    assert_eq!(e.file.path.as_ref(), Some(&entry));
}

#[test]
fn closing_tabs_during_a_module_step_preserves_the_debugger_on_the_entry() {
    let dir = Scratch::new();
    let entry = dir.path("main.tee");
    let module = dir.path("math.tee");
    fs::write(&entry, "import math as m\nPRINT(m::inc(1))").unwrap();
    fs::write(&module, "function inc(n) do\n    return n + 1\nend").unwrap();
    let paths = vec![dir.path("before.tee"), entry, dir.path("after.tee"), module];
    let mut e = Editor::from_paths(Mode::ViNormal, paths).unwrap();
    e.select_tab(1);
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    typed(&mut e, "s");
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    assert_eq!(e.active_tab(), 3);
    e.select_tab(0);
    ctrl(&mut e, 'w');
    e.select_tab(2);
    assert!(e.focused_execution().is_some());
    ctrl(&mut e, 'w');
    assert_eq!(e.active_tab(), 0);
    typed(&mut e, "c");
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(run.output.iter().any(|s| s == "2"));
}

#[test]
fn imported_module_breakpoints_follow_the_resolved_file_and_update_while_paused() {
    let dir = Scratch::new();
    let entry = dir.path("main.tee");
    let module = dir.path("math.2.tee");
    let other = dir.path("math.1.tee");
    let function = "function inc(n) do\n    result = n + 1\n    return result\nend";
    for path in [&module, &other] {
        fs::write(path, format!("{function}{}", "\n".repeat(20))).unwrap();
    }
    fs::write(
        &entry,
        "import math as m\na = 1\nb = m::inc(a)\nreturn m::inc(b)",
    )
    .unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![entry, other, module.clone()]).unwrap();
    e.select_tab(1);
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::F(9)); // This version and the entry both have a line 2.
    e.select_tab(2);
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::F(9));
    e.buffer.go_to_source(1, 0);

    e.select_tab(0);
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    let check_stop = |e: &mut Editor, command, line| {
        key(e, command);
        let run = wait_execution(e, |r| !r.active() || matches!(r.state, State::Paused(_)));
        assert!(
            matches!(&run.state, State::Paused(p) if p.reason == "breakpoint"
            && p.at.line == line && Path::new(&p.at.source) == path_key(&module))
        );
        assert_eq!((e.active_tab(), e.tabs().len()), (2, 3));
        assert_eq!((e.buffer.row() + 1, e.buffer.column()), (line as usize, 4));
        assert!(e.source_location(0).is_none());
        let screen = rendered(&mut View::default(), e, (140, 24), true).contents();
        assert!(screen.contains(&format!("{line}*>")), "{screen}");
        assert!(screen.contains("[Variables]") && screen.contains("Debug paused"));
    };
    check_stop(&mut e, KeyCode::F(8), 3);
    key(&mut e, KeyCode::F(9)); // Clear the only breakpoint on this module.
    key(&mut e, KeyCode::Up);
    key(&mut e, KeyCode::F(9));
    // The next stop is at the same caret position, now scrolled out of view.
    let mut view = View::default();
    view.handle(&mut e, mouse(MouseEventKind::ScrollDown, 5, 1), (140, 24));
    assert!(e.buffer.view.viewport.top > e.buffer.row());
    e.select_tab(0);
    check_stop(&mut e, KeyCode::Char('c'), 2);
    key(&mut e, KeyCode::F(8));
    let run = wait_execution(&mut e, |r| {
        !r.active() || matches!(r.state, State::Paused(_))
    });
    assert!(matches!(run.state, State::Finished));
    assert_eq!(e.active_tab(), 0);
}

#[test]
fn source_relative_imports_report_module_pauses_without_marking_the_entry() {
    let dir = Scratch::new();
    let module = dir.path("math.tee");
    fs::write(
        &module,
        "function inc(n) do\n    debug\n    return n + 1\nend",
    )
    .unwrap();
    let path = dir.path("new.tee");
    let mut e = Editor::new(ScriptFile::open(path.clone()).unwrap(), Mode::Standard);
    paste(&mut e, "import math as m\nreturn m::inc(2)");
    key(&mut e, KeyCode::F(7));
    assert!(wait_execution(&mut e, |r| !r.active())
        .output
        .iter()
        .any(|s| s == "Result: 3"));
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    typed(&mut e, "c");
    let run = wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    let State::Paused(p) = &run.state else {
        unreachable!()
    };
    assert_eq!(p.at.source, path_key(&module).to_string_lossy());
    assert_eq!((p.at.line, p.reason), (2, "debug"));
    assert!(run.entry_location().is_none());
    assert_eq!(
        (e.active_tab(), e.buffer.row(), e.buffer.column()),
        (1, 1, 4)
    );
    assert!(e.source_location(0).is_none());
    assert!(e.source_location(1).is_some());
    assert!(!path.exists());
}

#[test]
fn syntax_and_runtime_errors_focus_the_entry_line_and_handled_errors_print_once() {
    for (bad, line) in [
        ("x=1\ny = )", 2),
        ("x=1\nFAIL(\"oops\")", 2),
        (
            "onerror failure do\n    PRINT(\"handled at\", failure.line)\nend\nFAIL(\"oops\")",
            4,
        ),
    ] {
        let mut e = editor(bad, Mode::Standard);
        key(&mut e, KeyCode::F(7));
        let run = wait_execution(&mut e, |r| !r.active());
        assert!(
            matches!(run.state, State::Failed(Some(_))),
            "{:?}",
            run.output
        );
        assert_eq!(run.entry_location().unwrap().line, line);
        if bad.starts_with("onerror") {
            assert_eq!(run.output.iter().filter(|s| s.contains("oops")).count(), 1);
            assert!(run.output.iter().any(|s| s == "handled at 4"));
        }
        assert_eq!(e.buffer.row() + 1, line as usize);
    }
}

#[test]
fn run_and_debug_expose_the_stop_reason_and_skip_cleanup_for_killed_threads() {
    let source = r#"function work(key) do
    if key == "a" then
        STOP_THREAD([key], "requested")
    else
        KILL_THREAD(key, "forced")
    end
    onstop why do
        debug
        return "cleanup " + why.message
    end
end
multi jobs do
    thread a: work("a")
    thread b: work("b")
end
PRINT(jobs.a.status, jobs.a.value, jobs.b.status, jobs.b.value)"#;
    let mut e = editor(source, Mode::Standard);
    for start in [KeyCode::F(7), KeyCode::F(8)] {
        key(&mut e, start);
        if start == KeyCode::F(8) {
            wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
            key(&mut e, KeyCode::F(8));
            let run = wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
            assert!(matches!(&run.state, State::Paused(p) if p.reason == "debug"
                && p.at.line == 8 && p.thread == "work"
                && p.inspector.iter().any(|s| s.contains("why = ") && s.contains("requested"))));
            key(&mut e, KeyCode::F(8));
        }
        let run = wait_execution(&mut e, |r| !r.active());
        assert!(matches!(run.state, State::Finished), "{:?}", run.output);
        assert!(run
            .output
            .iter()
            .any(|s| s == "stopped cleanup requested stopped forced"));
        key(&mut e, KeyCode::Esc);
    }
}

#[test]
fn run_and_debug_honor_self_stops_at_thread_and_handler_returns() {
    let source = r#"function work(key) do
    return STOP_THREAD(key, "first")
    onstop why do
        if key == "b" then
            return [KILL_THREAD(key, "second"), 5]
        end
        return "handled " + why.message
    end
end
multi jobs do
    thread a: work("a")
    thread b: work("b")
    thread c: STOP_THREAD("c", "direct")
end
loop key, job in jobs do
    PRINT(key, job.status, job.ok, job.value)
end"#;
    for start in [KeyCode::F(7), KeyCode::F(8)] {
        let mut e = editor(source, Mode::Standard);
        key(&mut e, start);
        if start == KeyCode::F(8) {
            wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
            key(&mut e, KeyCode::F(8));
        }
        let run = wait_execution(&mut e, |r| !r.active());
        assert!(matches!(run.state, State::Finished), "{:?}", run.output);
        assert_eq!(
            run.output
                .iter()
                .take(3)
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "a stopped false handled first",
                "b stopped false first",
                "c stopped false direct"
            ]
        );
    }
}

#[test]
fn escape_returns_to_vi_normal_without_stopping_a_running_script() {
    let mut e = editor("PRINT(\"ready\")\nSLEEP(60000)", Mode::ViInsert);
    key(&mut e, KeyCode::F(7));
    wait_execution(&mut e, |r| r.output.iter().any(|s| s == "ready"));
    key(&mut e, KeyCode::Esc);
    assert!(e.mode == Mode::ViNormal);
    assert!(e.focused_execution().is_none());
    assert!(matches!(
        e.visible_execution().unwrap().state,
        State::Running
    ));
    typed(&mut e, "ix");
    key(&mut e, KeyCode::Esc);
    typed(&mut e, "x");
    key(&mut e, KeyCode::Esc);
    assert_eq!(e.buffer.text(), "PRINT(\"ready\")\nSLEEP(60000)");
    assert!(matches!(
        e.visible_execution().unwrap().state,
        State::Running
    ));
    modified(&mut e, KeyCode::Char('o'), KeyModifiers::ALT);
    assert!(e.focused_execution().is_some());
    key(&mut e, KeyCode::Esc);
    assert!(e.focused_execution().is_none());
    for f in [7, 8] {
        key(&mut e, KeyCode::F(f));
        assert!(e
            .visible_execution()
            .unwrap()
            .output
            .iter()
            .any(|s| s == "ready"));
    }
    key(&mut e, KeyCode::F(12));
    assert!(matches!(
        wait_execution(&mut e, |r| !r.active()).state,
        State::Stopped
    ));
}

#[test]
fn background_run_keeps_its_source_and_does_not_move_the_editor_caret_on_error() {
    let dir = Scratch::new();
    let finish = dir.path("finish");
    let source = format!(
        "PRINT(\"ready\")\nloop FILE_EXISTS({finish:?}) == false infinite do\n    SLEEP(10)\nend\nFAIL(\"original\")"
    );
    let mut e = editor(&source, Mode::Standard);
    key(&mut e, KeyCode::F(7));
    wait_execution(&mut e, |r| r.output.iter().any(|s| s == "ready"));
    key(&mut e, KeyCode::Esc);
    typed(&mut e, "// edited");
    assert!(e.buffer.text().starts_with("// edited"));
    fs::write(finish, "").unwrap();
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(run.state, State::Failed(_)));
    assert!(run.output.iter().any(|s| s.contains("original")));
    assert!(e.focused_execution().is_none());
    assert_eq!((e.buffer.row(), e.buffer.column()), (0, 9));
}

#[test]
fn stop_interrupts_running_sleep_and_a_paused_or_starting_debugger() {
    let mut e = editor(
        "PRINT(\"ready\")\nSLEEP(60000)\nPRINT(\"late\")",
        Mode::Standard,
    );
    key(&mut e, KeyCode::F(7));
    wait_execution(&mut e, |r| r.output.iter().any(|s| s == "ready"));
    key(&mut e, KeyCode::F(12));
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(run.state, State::Stopped));
    assert!(!run.output.iter().any(|s| s == "late"));
    for wait_for_entry in [false, true] {
        key(&mut e, KeyCode::F(8));
        if wait_for_entry {
            wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
            key(&mut e, KeyCode::Esc);
            assert!(matches!(
                e.focused_execution().unwrap().state,
                State::Paused(_)
            ));
        }
        typed(&mut e, "x");
        assert!(matches!(
            wait_execution(&mut e, |r| !r.active()).state,
            State::Stopped
        ));
    }
    key(&mut e, KeyCode::Esc);
    assert!(matches!(e.panel, Panel::Editing));
}

#[test]
fn stopping_at_a_multi_worker_break_ends_the_whole_script() {
    let source = "function work(n) do\n    debug\n    return n\nend\n\
                  multi jobs do\n    thread a: work(1)\n    thread b: work(2)\nend\nPRINT(\"late\")";
    let mut e = editor(source, Mode::Standard);
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    typed(&mut e, "c");
    let run = wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    assert!(matches!(&run.state, State::Paused(p) if p.reason == "debug"
        && p.thread == "work" && p.at.line == 2
        && p.inspector.iter().any(|s| matches!(s.trim(), "n = 1" | "n = 2"))));
    ctrl(&mut e, 'c');
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(run.state, State::Stopped));
    assert!(!run.output.iter().any(|s| s == "late"));
}

#[test]
fn breakpoints_use_editor_lines_and_preserve_multiline_cr_string_values() {
    let source = "word=\"가\r나\"; next=2\r\ndebug\rreturn word == \"가\\r나\"";
    let mut e = editor(source, Mode::Standard);
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::F(9));
    key(&mut e, KeyCode::F(7));
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(run.output.iter().any(|s| s == "Result: true"));
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    typed(&mut e, "c");
    let run = wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    assert!(
        matches!(&run.state, State::Paused(p) if p.reason == "breakpoint"
        && (p.at.line, p.at.column) == (2, 4))
    );
    assert!(e.buffer.text()[e.buffer.cursor()..].starts_with("next=2"));
    typed(&mut e, "c");
    let run = wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    assert!(matches!(&run.state, State::Paused(p) if p.reason == "debug" && p.at.line == 3));
    assert_eq!(e.buffer.text(), source);
}

#[test]
fn inspecting_a_nested_file_lines_value_keeps_it_lazy() {
    let dir = Scratch::new();
    let path = dir.path("lines.txt");
    fs::write(&path, "before\n").unwrap();
    let source = format!(
        "pending={{\"rows\": FILE_LINES(\"{}\")}}\ndebug\nPRINT(pending.rows.1)",
        path.to_string_lossy().replace('\\', "\\\\")
    );
    let mut e = editor(&source, Mode::Standard);
    key(&mut e, KeyCode::F(8));
    wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    typed(&mut e, "c");
    let run = wait_execution(&mut e, |r| matches!(r.state, State::Paused(_)));
    assert!(matches!(&run.state, State::Paused(p)
        if p.inspector.iter().any(|s| s.contains("pending =") && s.contains("<unread FILE_LINES"))));
    // A lazy read must still detect that the original file was truncated.
    fs::write(path, "").unwrap();
    typed(&mut e, "c");
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(&run.state, State::Failed(Some(at)) if at.line == 3));
    assert!(run.output.iter().any(|s| s.contains("was truncated")));
}

#[test]
fn output_history_keeps_the_latest_lines_and_the_typed_result() {
    let lines = (0..1060)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join("\\n");
    let mut e = editor(
        &format!("PRINT(\"{lines}\")\nreturn \"42\""),
        Mode::Standard,
    );
    key(&mut e, KeyCode::F(7));
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(run.state, State::Finished));
    assert_eq!(run.output.len(), 1000);
    assert_eq!(run.output[0], "61");
    assert_eq!(run.output[999], "Result: \"42\"");
}

#[test]
fn finishing_a_run_preserves_the_output_position_being_read() {
    let dir = Scratch::new();
    let finish = dir.path("finish");
    let script = format!(
        concat!(
            "loop i in [1..20] infinite do\n  PRINT(\"long output line\", i)\nend\n",
            "loop FILE_EXISTS({:?}) == false infinite do\n  SLEEP(10)\nend\nreturn 9"
        ),
        finish
    );
    let mut e = editor(&script, Mode::Standard);
    key(&mut e, KeyCode::F(7));
    wait_execution(&mut e, |r| r.output.len() == 20);
    e.execution.as_mut().unwrap().resize_output(8);
    key(&mut e, KeyCode::PageUp);
    key(&mut e, KeyCode::Right);
    let run = e.focused_execution().unwrap();
    let position = (run.first_row(DebugPane::Output, 10), run.variables_left);
    assert!(run.output_scroll > 0 && run.variables_left == 0);
    fs::write(finish, "").unwrap();
    let run = wait_execution(&mut e, |r| !r.active());
    assert_eq!(
        (run.first_row(DebugPane::Output, 10), run.variables_left),
        position
    );
    assert_eq!(run.output.back().unwrap(), "Result: 9");
}

#[test]
fn breakpoint_tracks_its_line_across_insert_delete_and_undo() {
    let mut e = editor("x=1\r\nPRINT(x)", Mode::Standard);
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::F(9));
    modified(&mut e, KeyCode::Home, KeyModifiers::CONTROL);
    paste(&mut e, "// note\n");
    assert_eq!(
        e.buffer.breakpoints.iter().copied().collect::<Vec<_>>(),
        [3]
    );
    ctrl(&mut e, 'z');
    assert_eq!(
        e.buffer.breakpoints.iter().copied().collect::<Vec<_>>(),
        [2]
    );
    key(&mut e, KeyCode::Down);
    ctrl(&mut e, 'x');
    assert!(e.buffer.breakpoints.is_empty());
}
