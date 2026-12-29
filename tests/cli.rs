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

/// A page that needs no font, for the target tests.
const RULE_PAGE: &str = r"\shipout\vbox{\hrule width 10pt}\end";

#[test]
fn the_personality_and_the_target_must_agree() {
    // docs/08 F5: a xetex run asked for DVI is refused, not written; a pdftex
    // run asked for XDV is the same mistake with the names swapped.
    let dir = scratch("personality-target");
    let tex = dir.join("page.tex");
    std::fs::write(&tex, RULE_PAGE).expect("the document is written");

    for (personality, target, message) in [
        (
            "xetex",
            "dvi",
            "the xetex personality writes XDV, not DVI",
        ),
        (
            "pdftex",
            "xdv",
            "the pdftex personality writes DVI, not XDV",
        ),
    ] {
        let out = prelum(&[
            tex.to_str().expect("a path"),
            "--personality",
            personality,
            "-T",
            target,
            "--output-directory",
            dir.to_str().expect("a path"),
        ]);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{} {target} must be a usage error: {}",
            personality,
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(message),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !dir.join("page.dvi").exists() && !dir.join("page.xdv").exists(),
            "a refused run writes nothing"
        );
    }
}

#[test]
fn the_target_names_the_format() {
    let dir = scratch("target-format");
    let tex = dir.join("page.tex");
    std::fs::write(&tex, RULE_PAGE).expect("the document is written");

    let cases = [("pdftex", "dvi", "dvi", 2), ("xetex", "xdv", "xdv", 7)];
    for (personality, target, extension, id) in cases {
        let out = prelum(&[
            tex.to_str().expect("a path"),
            "--personality",
            personality,
            "-T",
            target,
            "--jobname",
            personality,
            "--output-directory",
            dir.to_str().expect("a path"),
        ]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{} {target}: {}",
            personality,
            String::from_utf8_lossy(&out.stderr)
        );
        let bytes = std::fs::read(dir.join(format!("{personality}.{extension}")))
            .expect("the page list is there");
        assert_eq!(bytes[0], 247, "the file starts with pre");
        assert_eq!(bytes[1], id, "the format id byte");
    }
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
fn a_document_creates_a_subdirectory_for_openout() {
    let Some(fonts) = fonts() else { return };
    let dir = scratch("openout-nested");
    let tex = dir.join("hello.tex");
    let source = [
        DOCUMENT,
        r" \immediate\openout0=sub/notes \immediate\write0{one}\closeout0",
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
    let notes = std::fs::read_to_string(dir.join("sub/notes.tex")).expect("the stream's file");
    assert_eq!(notes, "one\n");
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
            // A name the engine has no meaning for: TeX reports it and goes
            // on, and the host still treats the run as failed.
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
        String::from_utf8_lossy(&out.stderr).contains("Undefined control sequence"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_pdf_colour_stack_selects_the_paint_inside_its_pair() {
    // pgf wraps a synced box in `pdf:bcolor [1]`/`pdf:bcolor [0]`; the
    // paint between them takes the colour the pair selected, and
    // `pdf:ecolor` puts the pair back.
    let dir = scratch("bcolor");
    let tex = dir.join("page.tex");
    std::fs::write(
        &tex,
        r"\shipout\vbox{%
\special{pdf:bcontent}%
\special{pdf:code 0 0 1 rg}%
\special{pdf:code 0 0 m 10 0 l 10 10 l 0 10 l h f}%
\special{pdf:bcolor [0]}%
\special{pdf:code 0 0 m 20 0 l 20 10 l 0 10 l h f}%
\special{pdf:ecolor}%
\special{pdf:code 0 0 m 30 0 l 30 10 l 0 10 l h f}%
\special{pdf:econtent}%
}\end",
    )
    .expect("the document is written");

    let out = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "svg",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let svg = std::fs::read_to_string(dir.join("page.svg")).expect("the SVG is there");
    assert_eq!(svg.matches("fill=\"#0000ff\"").count(), 2, "{svg}");
    assert_eq!(svg.matches("fill=\"#000000\"").count(), 1, "{svg}");
}

#[test]
fn an_extgstate_alpha_composites_the_form_it_names() {
    // `pdf:put @resources <</ExtGState ...>>` plus `/GS1 gs` inside a form:
    // the form composits at that alpha when it is placed.
    let dir = scratch("alpha");
    let tex = dir.join("page.tex");
    std::fs::write(
        &tex,
        r"\shipout\vbox{%
\special{pdf:bxobj @f width 10pt height 10pt}%
\special{pdf:put @resources <</ExtGState <</GS1 <</ca 0.5>>>>>>}%
\special{pdf:code /GS1 gs}%
\special{pdf:code 0 0 10 10 re f}%
\special{pdf:exobj}%
\special{pdf:uxobj @f}%
}\end",
    )
    .expect("the document is written");

    let out = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "svg",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let svg = std::fs::read_to_string(dir.join("page.svg")).expect("the SVG is there");
    assert!(svg.contains("opacity=\"0.5000\""), "{svg}");
}

#[test]
fn xetex_tfm_text_stays_classic_in_xdv() {
    let Some(fonts) = fonts() else { return };
    if !fonts.join("cmr10.tfm").is_file() {
        return;
    }
    let dir = scratch("xdv-tfm");
    let tex = dir.join("page.tex");
    std::fs::write(
        &tex,
        r"\font\a=cmr10 at 10pt \shipout\vbox{\hbox{\a H}}\end",
    )
    .expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "--personality",
        "xetex",
        "-T",
        "xdv",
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
    let bytes = std::fs::read(dir.join("page.xdv")).expect("the page list is there");
    assert_eq!(&bytes[..2], &[247, 7], "an XDV preamble");
    struct Widths;
    impl prelum_dvi::read::Metrics for Widths {
        fn width(&self, _name: &[u8], _size: i32, _ch: u32) -> Option<i32> {
            Some(655_360)
        }
    }
    let document = prelum_dvi::read::read(&bytes, &Widths).expect("classic XDV reads");
    assert_eq!(document.fonts[0].as_ref().expect("font 0").name, b"cmr10");
    match document.pages[0].items.as_slice() {
        [prelum_dvi::read::Item::Glyph { font, ch, .. }] => {
            assert_eq!(*font, 0);
            assert_eq!(*ch, u32::from(b'H'));
        }
        other => panic!("expected one classic glyph, got {other:?}"),
    }
}

#[test]
fn dvi_preamble_records_the_mag_parameter() {
    let Some(fonts) = fonts() else { return };
    let dir = scratch("dvi-mag");
    let tex = dir.join("mag.tex");
    let document = format!("\\mag=2000 {DOCUMENT}");
    std::fs::write(&tex, document).expect("the document is written");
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
    let dvi = std::fs::read(dir.join("mag.dvi")).expect("the DVI is there");
    assert!(dvi.len() >= 15, "a DVI preamble is at least 15 bytes");
    let mag = u32::from_be_bytes([dvi[10], dvi[11], dvi[12], dvi[13]]);
    assert_eq!(mag, 2000, "the DVI preamble carries eqtb \\mag");
}

#[test]
fn a_hidden_tex_file_is_found_with_its_extension() {
    // A name whose file part starts with a period already has an extension:
    // TeX adds `.tex` only when `cur_ext` is empty (tex.web:10374), so
    // `.tex` in an input directory is the file to open, not `.tex.tex`.
    let dir = scratch("hidden-tex");
    let inputs = dir.join("inputs");
    std::fs::create_dir_all(&inputs).expect("an input directory");
    std::fs::write(inputs.join(".tex"), r"\message{HIDDEN-FILE}").expect("the hidden file");
    let tex = dir.join("doc.tex");
    std::fs::write(
        &tex,
        r"\openin1 .tex \ifeof1 \message{MISSING}\else\message{FOUND}\fi \closein1 \end",
    )
    .expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "dvi",
        "--input-dir",
        inputs.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = std::fs::read_to_string(dir.join("doc.log")).expect("a log");
    assert!(log.contains("FOUND"), "{log}");
}

#[cfg(feature = "lua")]
#[test]
fn lua_char_given_token_pushes_like_a_chardef() {
    let dir = scratch("lua-char-given");
    let tex = dir.join("chardef.tex");
    std::fs::write(
        &tex,
        r#"\chardef\mytrue=1 \edef\pushed{\directlua{token.put_next(token.new(1, token.command_id("char_given")))}}\message{[\expandafter\ifx\pushed\mytrue T\else F\fi]}"#,
    )
    .expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "--personality",
        "luatex",
        "--lua",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = std::fs::read_to_string(dir.join("chardef.log")).expect("a log");
    assert!(log.contains("[T]"), "{log}");
}

#[cfg(feature = "lua")]
#[test]
fn lua_sprint_uses_the_named_catcode_table() {
    let dir = scratch("lua-sprint-table");
    let tex = dir.join("table.tex");
    std::fs::write(
        &tex,
        r#"\initcatcodetable2 \catcode`\0=9 \edef\x{\directlua{tex.sprint(2,status.shell_escape)}}\message{[\meaning\x]}"#,
    )
    .expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "--personality",
        "luatex",
        "--lua",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = std::fs::read_to_string(dir.join("table.log")).expect("a log");
    assert!(log.contains("macro:->0"), "{log}");
}

#[cfg(feature = "lua")]
#[test]
fn lua_set_macro_defines_a_macro_for_the_engine() {
    let dir = scratch("lua-set-macro");
    let tex = dir.join("macro.tex");
    std::fs::write(
        &tex,
        r#"\directlua{token.set_macro("luafoo", "OK")}\message{[\luafoo]}"#,
    )
    .expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "--personality",
        "luatex",
        "--lua",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = std::fs::read_to_string(dir.join("macro.log")).expect("a log");
    assert!(log.contains("[OK]"), "{log}");
}
