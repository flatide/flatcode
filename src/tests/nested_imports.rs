use super::*;

#[test]
fn a_module_uses_one_root_for_completion_hover_and_versioned_lookups() {
    let dir = Scratch::new();
    fs::create_dir(dir.path("lib")).unwrap();
    let path = dir.path("lib/report.2.tee");
    fs::write(dir.path("lib/utils.tee"), "function wrong() do end").unwrap();
    fs::write(dir.path("utils.1.tee"), "function pretty(value) do end").unwrap();
    fs::write(dir.path("lib/math.tee"), "function add(a, b) do end").unwrap();
    // Only the upper directory resolves both imports. The call isn't complete yet.
    let source = "import utils as u\nimport lib.math as m\nu::pretty(";
    let syntax = Syntax::new(source);
    let pos = source.find("pretty").unwrap();
    let completion = syntax.complete(source, pos, Some(&path)).unwrap();
    assert_eq!(completion.choices, ["pretty"]);
    assert_eq!(
        syntax
            .local_hover(source, pos, Some(&path), false)
            .as_deref(),
        Some("u::pretty(value)")
    );
    assert!(syntax.imported_module(source, &path, "other").is_none());
    // A noncanonical version must not silently complete from version 1.
    let source = "import utils.01 as u\nu::";
    assert!(Syntax::new(source)
        .imported_module(source, &path, "u")
        .is_none());
}

#[test]
fn checking_a_deep_error_selects_the_responsible_import_in_the_unsaved_buffer() {
    let dir = Scratch::new();
    fs::create_dir(dir.path("shop")).unwrap();
    fs::write(dir.path("first.tee"), "function ok() do end").unwrap();
    fs::write(dir.path("shop/report.tee"), "import shop.text as t").unwrap();
    let leaf = dir.path("shop/text.tee");
    fs::write(&leaf, "// line 1\nimport shop.missing as m").unwrap();
    let mut e = Editor::from_paths(Mode::Standard, vec![dir.path("main.tee")]).unwrap();
    let source = "import first as f\n// details\nimport shop.report as r\nPRINT(1)";
    paste(&mut e, source);
    ctrl(&mut e, 'k');
    assert!(
        e.message.starts_with("Module 'shop.missing' was not found"),
        "{}",
        e.message
    );
    assert!(e.message.contains("text.tee:2:1"), "{}", e.message);
    assert_eq!(e.buffer.cursor(), source.find("import shop").unwrap());
    assert!(!dir.path("main.tee").exists());
    fs::write(leaf, "function label() do end").unwrap();
    ctrl(&mut e, 'k');
    assert_eq!(e.message, "Syntax OK");
}

#[test]
fn nested_example_shares_state_across_aliases_without_reexporting_them() {
    let entry = Path::new(env!("CARGO_MANIFEST_DIR")).join("sample/21_nested_imports.tee");
    let mut e = Editor::from_paths(Mode::Standard, vec![entry.clone()]).unwrap();
    let source = e.buffer.text();
    assert!(e
        .propertee()
        .unwrap()
        .imported_module(source, &entry, "money")
        .is_none());
    key(&mut e, KeyCode::F(7));
    let run = wait_execution(&mut e, |r| !r.active());
    assert!(matches!(run.state, State::Finished), "{:?}", run.output);
    assert!(run.output.iter().any(|line| line == "1500 KRW"));
    assert!(run.output.iter().any(|line| line == "15 EUR"));
}
