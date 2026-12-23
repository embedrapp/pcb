#![cfg(not(target_os = "windows"))]

//! Two boards that resolve to one KiCad project folder.

use std::collections::BTreeMap;
use std::path::Path;

use pcb_test_utils::sandbox::Sandbox;

const PCB_TOML: &str = r#"
[workspace]
pcb-version = "0.4"

[board]
name = "main"
path = "main.zen"
"#;

fn board(declaration: &str, refs: &[&str]) -> String {
    let parts: String = refs
        .iter()
        .map(|name| {
            format!(
                r#"
Component(
    name = "{name}",
    prefix = "R",
    footprint = File("test.kicad_mod"),
    pin_defs = {{"P1": "1", "P2": "2"}},
    pins = {{"P1": vcc, "P2": gnd}},
)
"#
            )
        })
        .collect();
    format!("{declaration}\nvcc = Net(\"VCC\")\ngnd = Net(\"GND\")\n{parts}")
}

const FOOTPRINT: &str = r#"(footprint "test"
  (layer "F.Cu")
  (pad "1" smd rect (at -1 0) (size 1 1) (layers "F.Cu"))
  (pad "2" smd rect (at 1 0) (size 1 1) (layers "F.Cu"))
)
"#;

fn workspace() -> Sandbox {
    let mut sandbox = Sandbox::new();
    sandbox
        .write("pcb.toml", PCB_TOML)
        .write("test.kicad_mod", FOOTPRINT)
        .write(
            "main.zen",
            board(
                r#"Board(name="main", path="layout", layers=2)"#,
                &["A", "B"],
            ),
        );
    sandbox
}

/// Runs `pcbc ARGS`, returning whether it succeeded and what it printed to stderr.
fn run(sandbox: &mut Sandbox, args: &[&str]) -> (bool, String) {
    let output = sandbox
        .run("pcbc", args)
        .stderr_capture()
        .stdout_capture()
        .unchecked()
        .run()
        .expect("pcbc should execute");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn layout(sandbox: &mut Sandbox, file: &str) -> (bool, String) {
    run(sandbox, &["layout", "--no-open", file])
}

fn assert_laid_out(sandbox: &mut Sandbox, file: &str) {
    let (success, stderr) = layout(sandbox, file);
    assert!(success, "{file}: {stderr}");
}

fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().is_file())
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

#[test]
fn a_second_board_never_writes_into_the_first_boards_folder() {
    let mut sandbox = workspace();
    sandbox
        .write(
            "jig.zen",
            board(r#"Board(name="jig", path="./layout/", layers=2)"#, &["C"]),
        )
        .write(
            "computed.zen",
            board(
                "FOLDER = \"lay\" + \"out\"\nBoard(name=\"computed\", path=FOLDER, layers=2)",
                &["D"],
            ),
        );
    let folder = sandbox.default_cwd().join("layout");
    assert_laid_out(&mut sandbox, "main.zen");
    let before = files(&folder);
    assert!(before.contains_key("main.kicad_pcb"));

    for (file, name) in [("jig.zen", "jig"), ("computed.zen", "computed")] {
        for args in [
            &["layout", "--no-open", file][..],
            &["layout", "--check", file],
            &["apply", "--no-open", file],
        ] {
            let (success, stderr) = run(&mut sandbox, args);
            assert!(!success, "{args:?} should be refused");
            assert!(
                stderr.contains("Folder layout belongs to main.zen"),
                "{stderr}"
            );
            assert!(
                stderr.contains(&format!("\"layout-{name}\" for {file}")),
                "{stderr}"
            );
            assert_eq!(files(&folder), before, "{args:?} changed main's files");
        }
    }

    // The owner lays out again, and the second board gets on with its own folder.
    assert_laid_out(&mut sandbox, "main.zen");
    sandbox.write(
        "jig.zen",
        board(r#"Board(name="jig", path="layout-jig", layers=2)"#, &["C"]),
    );
    assert_laid_out(&mut sandbox, "jig.zen");
    assert_eq!(files(&folder)["main.kicad_pcb"], before["main.kicad_pcb"]);
}

#[test]
fn an_owner_with_a_computed_folder_keeps_it() {
    let mut sandbox = workspace();
    sandbox
        .write(
            "main.zen",
            board(
                "NAME = \"ma\" + \"in\"\nBoard(name=NAME, path=\"lay\" + \"out\", layers=2)",
                &["A"],
            ),
        )
        .write(
            "jig.zen",
            board(r#"Board(name="jig", path="layout", layers=2)"#, &["C"]),
        );
    assert_laid_out(&mut sandbox, "main.zen");
    let (success, stderr) = layout(&mut sandbox, "jig.zen");
    assert!(!success);
    assert!(stderr.contains("belongs to main.zen"), "{stderr}");
    assert_laid_out(&mut sandbox, "main.zen");
}

#[test]
fn a_copied_source_with_the_same_board_name_does_not_take_the_folder() {
    let mut sandbox = workspace();
    sandbox.write(
        "copy.zen",
        board(r#"Board(name="main", path="layout", layers=2)"#, &["C"]),
    );
    assert_laid_out(&mut sandbox, "main.zen");
    let (success, stderr) = layout(&mut sandbox, "copy.zen");
    assert!(!success);
    assert!(stderr.contains("belongs to main.zen"), "{stderr}");
    // Its files already carry this name, so renaming them is no way out.
    assert!(
        stderr.contains("change the folder in main.zen instead."),
        "{stderr}"
    );
    assert_laid_out(&mut sandbox, "main.zen");
}

#[test]
fn a_renamed_board_keeps_its_folder_or_is_told_how_to() {
    let mut sandbox = workspace();
    let folder = sandbox.default_cwd().join("layout");
    sandbox.write(
        "board.zen",
        board(r#"Board(name="old", path="layout", layers=2)"#, &["A"]),
    );
    std::fs::remove_file(sandbox.default_cwd().join("main.zen")).unwrap();
    assert_laid_out(&mut sandbox, "board.zen");

    // Alone in its folder, a renamed board carries on.
    let renamed = board(r#"Board(name="new", path="layout", layers=2)"#, &["A"]);
    sandbox.write("board.zen", &renamed);
    assert_laid_out(&mut sandbox, "board.zen");

    // Unless a source that may declare a board there cannot be read.
    sandbox
        .write("board.zen", renamed.replace("\"new\"", "\"newer\""))
        .write(
            "broken.zen",
            "Board(name=\"broken\", path=missing, layers=2)",
        );
    let (success, stderr) = layout(&mut sandbox, "board.zen");
    assert!(!success);
    assert!(stderr.contains("may belong to broken.zen"), "{stderr}");
    std::fs::remove_file(sandbox.default_cwd().join("broken.zen")).unwrap();

    // Renamed again beside a board sharing the folder, the files name neither.
    sandbox
        .write("board.zen", renamed.replace("\"new\"", "\"newer\""))
        .write(
            "jig.zen",
            board(r#"Board(name="jig", path="layout", layers=2)"#, &["C"]),
        );
    let before = files(&folder);
    for file in ["board.zen", "jig.zen"] {
        let (success, stderr) = layout(&mut sandbox, file);
        assert!(!success);
        assert!(stderr.contains("do not show which board"), "{stderr}");
        assert_eq!(files(&folder), before);
    }

    // Following the advice, renaming the KiCad files settles it.
    for (name, _) in before.iter().filter(|(name, _)| name.starts_with("old.")) {
        std::fs::rename(
            folder.join(name),
            folder.join(name.replace("old.", "newer.")),
        )
        .unwrap();
    }
    assert_laid_out(&mut sandbox, "board.zen");
    assert!(!layout(&mut sandbox, "jig.zen").0);
}

/// A board's KiCad files are named `old`, and the board alone in the folder `new`.
fn renamed_board() -> Sandbox {
    let mut sandbox = workspace();
    std::fs::remove_file(sandbox.default_cwd().join("main.zen")).unwrap();
    sandbox.write(
        "board.zen",
        board(r#"Board(name="old", path="layout", layers=2)"#, &["A"]),
    );
    assert_laid_out(&mut sandbox, "board.zen");
    sandbox.write(
        "board.zen",
        board(r#"Board(name="new", path="layout", layers=2)"#, &["A"]),
    );
    sandbox
}

#[test]
fn a_folder_chosen_by_an_input_is_not_overwritten() {
    for (declaration, claim) in [
        (
            r#"Board(name="main", path="layout-" + rev, layers=2)"#,
            "named after main.zen",
        ),
        (
            r#"Board(name="x-" + rev, path="layout-" + rev, layers=2)"#,
            "may belong to main.zen",
        ),
    ] {
        // Starlark allows a space before the arguments.
        let config = if claim.starts_with("named") {
            "config ("
        } else {
            "config("
        };
        let mut sandbox = workspace();
        sandbox
            .write(
                "main.zen",
                board(
                    &format!("rev = {config}\"rev\", str, default=\"a\")\n{declaration}"),
                    &["A"],
                ),
            )
            .write(
                "jig.zen",
                board(r#"Board(name="jig", path="layout-b", layers=2)"#, &["C"]),
            );
        let main = ["layout", "--no-open", "--config", "rev=b", "main.zen"];
        let (success, stderr) = run(&mut sandbox, &main);
        assert!(success, "{stderr}");
        let folder = sandbox.default_cwd().join("layout-b");
        let before = files(&folder);

        let (success, stderr) = layout(&mut sandbox, "jig.zen");
        assert!(!success, "{declaration}");
        assert!(stderr.contains(claim), "{stderr}");
        assert_eq!(files(&folder), before);
        let (success, stderr) = run(&mut sandbox, &main);
        assert!(success, "{stderr}");
    }
}

#[test]
fn modules_that_need_inputs_do_not_stop_a_renamed_board() {
    let mut sandbox = renamed_board();
    sandbox
        .write(
            "m1.zen",
            "variant = config(\"variant\", str)\nLayout(name=\"mod\", path=\"layout/\" + variant)\n",
        )
        .write(
            "m2.zen",
            "n = config(\"n\", int)\nif n < 1:\n    fail(\"n\")\nLayout(name=\"mod\", path=\"m\" + str(n))\n",
        )
        .write(
            "m3.zen",
            "n = config(\"n\", int)\nLayout(name=\"mod\")\nif n < 1:\n    fail(\"n\")\n",
        );
    assert_laid_out(&mut sandbox, "board.zen");
}

#[test]
fn every_project_call_in_a_source_counts() {
    let mut sandbox = workspace();
    sandbox
        .write(
            "main.zen",
            board(
                "Layout(name=\"x\", path=\"other\")\nBoard(name=\"main\", path=\"layout\", layers=2)",
                &["A"],
            ),
        )
        .write(
            "jig.zen",
            board(r#"Board(name="jig", path="layout", layers=2)"#, &["C"]),
        );
    assert_laid_out(&mut sandbox, "main.zen");
    let folder = sandbox.default_cwd().join("layout");
    let before = files(&folder);
    let (success, stderr) = layout(&mut sandbox, "jig.zen");
    assert!(!success);
    assert!(stderr.contains("belongs to main.zen"), "{stderr}");
    assert_eq!(files(&folder), before);
}

#[test]
fn apply_never_writes_another_boards_schematic() {
    let source = |declaration: &str, value: &str| {
        format!(
            r#"{declaration}
Resistor = Module("@stdlib/generics/Resistor.zen")
Resistor(name="R1", value="{value}", package="0402", P1=Net("LEFT"), P2=Net("RIGHT"))
"#
        )
    };
    let mut sandbox = workspace();
    sandbox
        .write(
            "main.zen",
            source(
                r#"Board(name="main", path="layout", layers=2, schematic=True)"#,
                "1kohms",
            ),
        )
        .write(
            "jig.zen",
            source(
                r#"Board(name="jig", path="layout", layers=2, schematic=True)"#,
                "2kohms",
            ),
        )
        // Links a schematic only, so no layout check can refuse it.
        .write(
            "sheet.zen",
            source(
                r#"Project(name="sheet", path="layout", layout=False)"#,
                "3kohms",
            ),
        );
    let apply = ["apply", "--no-open", "main.zen"];
    let (success, stderr) = run(&mut sandbox, &apply);
    assert!(success, "{stderr}");
    let folder = sandbox.default_cwd().join("layout");
    let before = files(&folder);
    assert!(before.contains_key("main.kicad_sch"));

    for args in [
        &["apply", "schematic", "--no-open", "jig.zen"][..],
        &["apply", "--no-open", "jig.zen"],
        &["apply", "schematic", "--no-open", "sheet.zen"],
        &["apply", "--no-open", "sheet.zen"],
    ] {
        let (success, stderr) = run(&mut sandbox, args);
        assert!(!success, "{args:?} should be refused");
        assert!(stderr.contains("belongs to main.zen"), "{stderr}");
        assert_eq!(files(&folder), before, "{args:?} changed main's files");
    }
    let (success, stderr) = run(&mut sandbox, &apply);
    assert!(success, "{stderr}");
}

#[test]
fn an_overwritten_project_goes_back_to_the_board_it_is_named_after() {
    let mut sandbox = workspace();
    sandbox
        .write(
            "main.zen",
            board(
                "rev = config(\"rev\", str, default=\"a\")\nBoard(name=\"main\", path=\"layout-\" + rev, layers=2)",
                &["A"],
            ),
        )
        .write(
            "third.zen",
            board(r#"Board(name="third", path="layout-b", layers=2)"#, &["C"]),
        )
        .write(
            "jig.zen",
            board(r#"Board(name="jig", path="layout-b", layers=2)"#, &["C"]),
        );
    let main = ["layout", "--no-open", "--config", "rev=b", "main.zen"];
    let (success, stderr) = run(&mut sandbox, &main);
    assert!(success, "{stderr}");
    // What an earlier pcb left after laying out jig over main.
    let project = sandbox.default_cwd().join("layout-b/main.kicad_pro");
    let mut settings: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&project).unwrap()).unwrap();
    settings["text_variables"]["PCB_NAME"] = "jig".into();
    std::fs::write(&project, settings.to_string()).unwrap();

    let (success, stderr) = layout(&mut sandbox, "jig.zen");
    assert!(!success);
    assert!(stderr.contains("named after main.zen"), "{stderr}");
}

#[test]
fn separate_layout_and_schematic_projects_keep_their_own_names() {
    let mut sandbox = workspace();
    let source = |declaration: &str| {
        format!(
            r#"{declaration}
Resistor = Module("@stdlib/generics/Resistor.zen")
Resistor(name="R1", value="1kohms", package="0402", P1=Net("LEFT"), P2=Net("RIGHT"))
"#
        )
    };
    sandbox
        .write(
            "main.zen",
            source(
                "Layout(name=\"board\", path=\"board-layout\")\nProject(name=\"sheet\", path=\"schematic\", layout=False)",
            ),
        )
        .write(
            "jig.zen",
            source(r#"Project(name="jig", path="schematic", layout=False)"#),
        );
    let apply = ["apply", "--no-open", "main.zen"];
    let (success, stderr) = run(&mut sandbox, &apply);
    assert!(success, "{stderr}");
    let (success, stderr) = run(
        &mut sandbox,
        &["apply", "schematic", "--no-open", "jig.zen"],
    );
    assert!(!success);
    assert!(stderr.contains("belongs to main.zen"), "{stderr}");
    let (success, stderr) = run(&mut sandbox, &apply);
    assert!(success, "{stderr}");
}
