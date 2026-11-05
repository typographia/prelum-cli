//! Font maps: which program a TeX font name is drawn from.
//!
//! The map is a driver concern, so these tests drive the binary the way a
//! user would: a document, a map file, and the SVG that comes out.  The
//! difference they check is the program's, not a byte offset: two runs that
//! draw `A` with different programs must not produce the same file.
//!
//! Everything here is skipped when the TeX Live tree is absent.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Where the TeX Live tree is, if it is anywhere.
fn texlive() -> Option<PathBuf> {
    let root = PathBuf::from("/usr/share/texlive/texmf-dist");
    let cm = root.join("fonts/type1/public/amsfonts/cm/cmr10.pfb");
    cm.exists().then_some(root)
}

/// A directory of its own, emptied first.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prelum-fontmap-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

/// The document every test sets: one `A` in cmr10, in a paragraph so that a
/// page exists to draw.
fn document(dir: &Path) {
    std::fs::write(dir.join("a.tex"), "\\font\\a=cmr10 \\a A\\par\\end\n")
        .expect("the document is written");
}

/// Run the port with a map, writing `name.svg`.
fn run(root: &Path, dir: &Path, map: &Path, encoding: bool, name: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_prelum"));
    command
        .current_dir(dir)
        .args(["-T", "svg", "-o"])
        .arg(format!("{name}.svg"))
        .args(["--font-dir"])
        .arg(root.join("fonts/tfm/public/cm"))
        .args(["--font-dir"])
        .arg(root.join("fonts/type1/public/amsfonts/cm"))
        .args(["--map-file"])
        .arg(map);
    if encoding {
        command.args(["--encoding-dir"]).arg(dir);
    }
    command.arg("a.tex");
    command.output().expect("the binary runs")
}

fn svg(dir: &Path, name: &str) -> Vec<u8> {
    std::fs::read(dir.join(format!("{name}.svg"))).expect("the SVG is written")
}

#[test]
fn a_map_line_chooses_the_program() {
    let Some(root) = texlive() else {
        return;
    };
    let dir = scratch("program");
    document(&dir);
    std::fs::write(dir.join("regular.map"), "cmr10 CMR10 <cmr10.pfb\n").expect("a map");
    std::fs::write(dir.join("bold.map"), "cmr10 CMB10 <cmb10.pfb\n").expect("a map");

    let plain = run(&root, &dir, &dir.join("regular.map"), false, "regular");
    assert!(
        plain.status.success(),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );
    let bold = run(&root, &dir, &dir.join("bold.map"), false, "bold");
    assert!(
        bold.status.success(),
        "{}",
        String::from_utf8_lossy(&bold.stderr)
    );

    assert_ne!(
        svg(&dir, "regular"),
        svg(&dir, "bold"),
        "the map must decide which program is drawn"
    );
}

#[test]
fn a_map_line_chooses_the_encoding() {
    let Some(root) = texlive() else {
        return;
    };
    let dir = scratch("encoding");
    document(&dir);
    std::fs::write(dir.join("regular.map"), "cmr10 CMR10 <cmr10.pfb\n").expect("a map");
    // Code 65 is `A` in the TFM; this encoding says it is `B`.
    let mut names = vec!["/.notdef"; 256];
    names[65] = "/B";
    std::fs::write(
        dir.join("swap.enc"),
        format!("/TestEncoding [\n{}\n] def\n", names.join("\n")),
    )
    .expect("an encoding");
    std::fs::write(dir.join("swap.map"), "cmr10 CMR10 <swap.enc <cmr10.pfb\n").expect("a map");

    let plain = run(&root, &dir, &dir.join("regular.map"), false, "regular");
    assert!(
        plain.status.success(),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );
    let swapped = run(&root, &dir, &dir.join("swap.map"), true, "swapped");
    assert!(
        swapped.status.success(),
        "{}",
        String::from_utf8_lossy(&swapped.stderr)
    );

    assert_ne!(
        svg(&dir, "regular"),
        svg(&dir, "swapped"),
        "the encoding must decide which glyph the code names"
    );
}

#[test]
fn a_map_line_that_names_a_missing_file_is_an_error() {
    let Some(root) = texlive() else {
        return;
    };
    let dir = scratch("missing");
    document(&dir);
    std::fs::write(dir.join("missing.map"), "cmr10 CMR10 <nothere.pfb\n").expect("a map");
    let run = run(&root, &dir, &dir.join("missing.map"), false, "missing");
    assert!(!run.status.success(), "a missing program is an error");
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("nothere.pfb"),
        "the message names the file: {}",
        String::from_utf8_lossy(&run.stderr)
    );
}

/// The Latin Modern OpenType program, if the system has one.
fn opentype() -> Option<PathBuf> {
    let path = PathBuf::from("/usr/share/texmf/fonts/opentype/public/lm/lmroman10-regular.otf");
    path.exists().then_some(path)
}

#[test]
fn an_opentype_program_is_drawn_as_outlines() {
    let Some(root) = texlive() else {
        return;
    };
    let Some(program) = opentype() else {
        return;
    };
    let dir = scratch("opentype");
    document(&dir);
    std::fs::write(
        dir.join("otf.map"),
        "cmr10 LMROMAN10 <lmroman10-regular.otf\n",
    )
    .expect("a map");

    let output = Command::new(env!("CARGO_BIN_EXE_prelum"))
        .current_dir(&dir)
        .args(["-T", "svg", "--outlines", "-o", "otf.svg"])
        .args(["--font-dir"])
        .arg(root.join("fonts/tfm/public/cm"))
        .args(["--font-dir"])
        .arg(program.parent().expect("a directory"))
        .args(["--map-file"])
        .arg(dir.join("otf.map"))
        .arg("a.tex")
        .output()
        .expect("the binary runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let plain = svg(&dir, "otf");
    let text = String::from_utf8(plain.clone()).expect("the SVG is text");
    assert!(text.contains("<use "), "the glyph is placed as a use");
    assert!(!text.contains("@font-face"), "no font is embedded");
    assert!(text.contains("<path id="), "the glyph has an outline");

    // The same program through an encoding that calls code 65 `B`: the name
    // is what selects the glyph, so the drawing must change.
    let mut names = vec!["/.notdef"; 256];
    names[65] = "/B";
    std::fs::write(
        dir.join("swap.enc"),
        format!("/TestEncoding [\n{}\n] def\n", names.join("\n")),
    )
    .expect("an encoding");
    std::fs::write(
        dir.join("swap.map"),
        "cmr10 LMROMAN10 <swap.enc <lmroman10-regular.otf\n",
    )
    .expect("a map");
    let swapped = Command::new(env!("CARGO_BIN_EXE_prelum"))
        .current_dir(&dir)
        .args(["-T", "svg", "--outlines", "-o", "swapped.svg"])
        .args(["--font-dir"])
        .arg(root.join("fonts/tfm/public/cm"))
        .args(["--font-dir"])
        .arg(program.parent().expect("a directory"))
        .args(["--encoding-dir"])
        .arg(&dir)
        .args(["--map-file"])
        .arg(dir.join("swap.map"))
        .arg("a.tex")
        .output()
        .expect("the binary runs");
    assert!(
        swapped.status.success(),
        "{}",
        String::from_utf8_lossy(&swapped.stderr)
    );
    assert_ne!(
        plain,
        svg(&dir, "swapped"),
        "the encoding selects the glyph"
    );
}
