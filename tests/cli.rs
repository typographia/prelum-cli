//! The command line: a document in, an SVG out.
//!
//! These run the binary, because the thing under test is the wiring — the
//! arguments, the font search, the exit codes — and not any one library.

use std::path::{Path, PathBuf};
use std::process::Command;

/// cmr10.tfm and cmr10.pfb, from the reference tree.
fn fonts() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../refs/engines/texlive-source/texk/dvipdfm-x/tests");
    path.exists().then_some(path)
}

/// A directory of its own, emptied first.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prelum-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn prelum(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_prelum"))
        .args(args)
        .output()
        .expect("the binary runs")
}

const DOCUMENT: &str = concat!(
    r"\hsize=100pt \parindent=0pt \vsize=200pt \topskip=10pt \maxdepth=5pt ",
    r"\baselineskip=0pt \lineskip=0pt \lineskiplimit=0pt ",
    r"\font\a=cmr10 \a office\par\penalty-10000",
);

#[test]
fn a_document_becomes_an_svg() {
    let Some(fonts) = fonts() else { return };
    let dir = scratch("svg");
    let tex = dir.join("hello.tex");
    std::fs::write(&tex, DOCUMENT).expect("the document is written");

    let out = prelum(&[
        tex.to_str().expect("a path"),
        "--font-dir",
        fonts.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let svg = std::fs::read_to_string(dir.join("hello.svg")).expect("the SVG is there");
    assert!(svg.contains(r#"@font-face{font-family:"cmr10""#), "{svg}");
    assert!(
        svg.contains("\u{FB03}"),
        "office sets the ffi ligature: {svg}"
    );
    assert!(dir.join("hello.log").exists(), "a log is written too");
}

#[test]
fn the_job_name_names_the_output() {
    let Some(fonts) = fonts() else { return };
    let dir = scratch("jobname");
    let tex = dir.join("hello.tex");
    std::fs::write(&tex, DOCUMENT).expect("the document is written");

    let out = prelum(&[
        tex.to_str().expect("a path"),
        "--font-dir",
        fonts.to_str().expect("a path"),
        "--jobname",
        "page",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert!(dir.join("page.svg").exists());
    assert!(dir.join("page.log").exists());
}

#[test]
fn a_missing_font_is_an_io_error() {
    // The metrics are there and the shapes are not: the layout runs, and the
    // writer cannot embed a font it has no program for.
    let Some(fonts) = fonts() else { return };
    let dir = scratch("nofont");
    let tex = dir.join("hello.tex");
    std::fs::write(&tex, DOCUMENT).expect("the document is written");
    std::fs::copy(fonts.join("cmr10.tfm"), dir.join("cmr10.tfm")).expect("the metrics copy");

    let out = prelum(&[tex.to_str().expect("a path")]);
    assert_eq!(out.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cannot find cmr10.pfb"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_document_becomes_a_dvi() {
    let Some(fonts) = fonts() else { return };
    let dir = scratch("dvi");
    let tex = dir.join("hello.tex");
    std::fs::write(&tex, DOCUMENT).expect("the document is written");

    let out = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "dvi",
        "--font-dir",
        fonts.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let dvi = std::fs::read(dir.join("hello.dvi")).expect("the DVI is there");
    assert_eq!(dvi[0], 247, "the file starts with pre");
    assert!(dvi.windows(5).any(|w| w == b"cmr10"), "the font is defined");
    assert_eq!(&dvi[dvi.len() - 4..], &[223, 223, 223, 223]);
    assert!(dir.join("hello.log").exists(), "a log is written too");
}

#[test]
fn a_document_writes_its_own_file() {
    let Some(fonts) = fonts() else { return };
    let dir = scratch("openout");
    let tex = dir.join("hello.tex");
    let source = [
        DOCUMENT,
        r" \immediate\openout0=notes \immediate\write0{one}",
        r" \immediate\write0{two}\closeout0",
    ]
    .concat();
    std::fs::write(&tex, source).expect("the document is written");

    let out = prelum(&[
        tex.to_str().expect("a path"),
        "--font-dir",
        fonts.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let notes = std::fs::read_to_string(dir.join("notes.tex")).expect("the stream's file");
    assert_eq!(notes, "one\ntwo\n");
}

#[test]
fn a_dvi_compares_with_itself() {
    let Some(fonts) = fonts() else { return };
    let dir = scratch("dvi-diff");
    let tex = dir.join("hello.tex");
    std::fs::write(&tex, DOCUMENT).expect("the document is written");
    let font_dir = fonts.to_str().expect("a path");

    let out = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "dvi",
        "--font-dir",
        font_dir,
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(out.status.code(), Some(0));

    let dvi = dir.join("hello.dvi");
    let out = prelum(&[
        "dvi-diff",
        dvi.to_str().expect("a path"),
        dvi.to_str().expect("a path"),
        "--font-dir",
        font_dir,
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("set the same items"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn an_unknown_target_is_a_usage_error() {
    let out = prelum(&["-T", "ps", "nothing.tex"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("-T ps is not a target"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn an_unknown_control_sequence_is_a_typesetting_error() {
    let Some(fonts) = fonts() else { return };
    let dir = scratch("unsupported");
    let tex = dir.join("hello.tex");
    std::fs::write(
        &tex,
        concat!(
            r"\hsize=100pt \vsize=200pt \font\a=cmr10 \a hi\par",
            // A name the engine has no meaning for: the run stops where it
            // stands, which is what an unimplemented command does too.
            "\\frobnicate",
        ),
    )
    .expect("the document is written");

    let out = prelum(&[
        tex.to_str().expect("a path"),
        "--font-dir",
        fonts.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("is not implemented yet"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
