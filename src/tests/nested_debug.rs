use super::*;

// Both files use the alias "m", but only the intermediate module imports math.
fn project(dir: &Scratch) -> (PathBuf, PathBuf, PathBuf) {
    let entry = dir.path("main.tee");
    let invoice = dir.path("shop/invoice.tee");
    let math = dir.path("shop/math.1.tee");
    fs::create_dir(dir.path("shop")).unwrap();
    fs::write(
        &entry,
        "import shop.invoice as m\na = m::total(5)\nPRINT(m::total(a))",
    )
    .unwrap();
    fs::write(
        &invoice,
        "import shop.math.1 as m\nfunction total(n) do\n    return m::inc(n)\nend",
    )
    .unwrap();
    fs::write(
        &math,
        "function inc(n) do\n    result = n + 1\n    return result\nend",
    )
    .unwrap();
    fs::write(
        dir.path("shop/math.2.tee"),
        "function inc(n) do\n    return n + 2\nend",
    )
    .unwrap();
    (entry, invoice, math)
}

fn pause(e: &mut Editor, command: KeyCode, file: &Path, line: u32, reason: &str) {
    key(e, command);
    let run = wait_execution(e, |r| !r.active() || matches!(r.state, State::Paused(_)));
    let State::Paused(p) = &run.state else {
        panic!("expected pause in {}: {:?}", file.display(), run.output);
    };
    assert_eq!((p.reason, p.at.line), (reason, line));
    assert_eq!(path_key(Path::new(&p.at.source)), path_key(file));
    assert_eq!(path_key(e.file.path.as_ref().unwrap()), path_key(file));
    assert_eq!(e.buffer.row() + 1, line as usize);
}

#[test]
fn continue_honors_initial_and_updated_breakpoints_in_a_nested_versioned_module() {
    let dir = Scratch::new();
    let (entry, _, math) = project(&dir);
    let mut e = Editor::from_paths(Mode::Standard, vec![entry.clone(), math.clone()]).unwrap();
    e.select_tab(1);
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::F(9));
    e.select_tab(0);
    pause(&mut e, KeyCode::F(8), &entry, 2, "entry");
    pause(&mut e, KeyCode::F(8), &math, 2, "breakpoint");
    key(&mut e, KeyCode::F(9));
    key(&mut e, KeyCode::Down);
    key(&mut e, KeyCode::F(9));
    pause(&mut e, KeyCode::F(8), &math, 3, "breakpoint");
    key(&mut e, KeyCode::F(9));
    typed(&mut e, "c");
    let run = wait_execution(&mut e, |r| {
        !r.active() || matches!(r.state, State::Paused(_))
    });
    assert!(matches!(run.state, State::Finished));
    assert!(run.output.iter().any(|line| line == "7"));
}

#[test]
fn step_into_opens_each_nested_tab_and_accepts_its_first_breakpoint_mid_run() {
    let dir = Scratch::new();
    let (entry, invoice, math) = project(&dir);
    let mut e = Editor::new(ScriptFile::open(entry.clone()).unwrap(), Mode::Standard);
    pause(&mut e, KeyCode::F(8), &entry, 2, "entry");
    pause(&mut e, KeyCode::F(11), &invoice, 3, "step");
    pause(&mut e, KeyCode::F(11), &math, 2, "step");
    key(&mut e, KeyCode::F(9));
    pause(&mut e, KeyCode::Char('c'), &math, 2, "breakpoint");
    assert_eq!((e.tabs().len(), e.active_tab()), (3, 2));
}

#[test]
fn circular_import_fails_at_the_offending_module_before_the_entry_pause() {
    let dir = Scratch::new();
    let (entry, _, math) = project(&dir);
    fs::write(&math, "// cycle\nimport shop.invoice as invoice").unwrap();
    let mut e = Editor::new(ScriptFile::open(entry).unwrap(), Mode::Standard);
    key(&mut e, KeyCode::F(8));
    let run = wait_execution(&mut e, |r| {
        !r.active() || matches!(r.state, State::Paused(_))
    });
    let State::Failed(Some(at)) = &run.state else {
        panic!("expected circular import error: {:?}", run.output);
    };
    assert_eq!(Path::new(&at.source), path_key(&math));
    assert_eq!(at.line, 2);
    assert!(run
        .output
        .iter()
        .any(|line| line.contains("Circular import: shop.invoice -> shop.math.1 -> shop.invoice")));
}
