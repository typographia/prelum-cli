//! XeTeX math fonts through the command line.
//!
//! A native OpenType math font is named the way unicode-math names it, with
//! or without its extension; the expander's extension guess and the CLI's
//! scene font lookup both have to find `latinmodern-math.otf`, and the MATH
//! constants and glyph variants have to reach the formula layout.

use std::path::PathBuf;
use std::process::Command;

fn math_font_dir() -> Option<PathBuf> {
    [
        "/usr/share/texmf/fonts/opentype/public/lm-math",
        "/usr/share/texlive/texmf-dist/fonts/opentype/public/lm-math",
        "/usr/local/texlive/texmf-dist/fonts/opentype/public/lm-math",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|dir| dir.join("latinmodern-math.otf").is_file())
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "prelum-cli-xetex-math-{}-{name}",
        std::process::id()
    ));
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

fn document(font: &str) -> String {
    let mut families = String::new();
    for size in ["textfont", "scriptfont", "scriptscriptfont"] {
        for family in 0..4 {
            families.push_str(&format!("\\{size}{family}=\\m "));
        }
    }
    format!(
        "\\font\\m=\"[{font}]\" at 10pt {families}
         \\setbox0=\\hbox{{$\\displaystyle {{a\\over b}}$}}
         \\setbox1=\\hbox{{$\\Uradical 0 \"221A {{x}}$}}
         \\setbox2=\\hbox{{$\\Umathaccent fixed 0 0 \"0302 {{x}}$}}
         \\count1=\\ht0 \\count2=\\dp0 \\count3=\\wd0
         \\count4=\\ht1 \\count5=\\dp1 \\count6=\\wd1
         \\count7=\\ht2 \\count8=\\dp2 \\count9=\\wd2
         \\message{{[\\the\\count1][\\the\\count2][\\the\\count3][\\the\\count4][\\the\\count5][\\the\\count6][\\the\\count7][\\the\\count8][\\the\\count9]}}
         \\shipout\\vbox{{\\box0}}\\end
        "
    )
}

#[test]
fn a_native_math_font_resolves_with_or_without_its_extension() {
    let Some(font_dir) = math_font_dir() else {
        eprintln!("skipping: Latin Modern Math is not installed");
        return;
    };
    for (label, font) in [
        ("with-extension", "latinmodern-math.otf"),
        ("without-extension", "latinmodern-math"),
    ] {
        let dir = scratch(label);
        let tex = dir.join("math.tex");
        std::fs::write(&tex, document(font)).expect("the document is written");
        let out = prelum(&[
            tex.to_str().expect("a path"),
            "--personality",
            "xetex",
            "-T",
            "svg",
            "--outlines",
            "--font-dir",
            font_dir.to_str().expect("a path"),
            "--output-directory",
            dir.to_str().expect("a path"),
        ]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{label}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let log = std::fs::read_to_string(dir.join("math.log")).expect("the log is there");
        assert!(
            log.contains("[737280][456786][521666][524615][156959][902431][481034][0][356516]"),
            "{label}: {log}"
        );
        assert!(log.contains("[481034]"), "{label}: {log}");
        let svg = std::fs::read_to_string(dir.join("math.svg")).expect("the SVG is there");
        assert!(svg.contains("<svg"), "{label}: {svg}");
        assert!(svg.contains("<path"), "{label}: {svg}");
    }
}
#[test]
fn a_native_math_font_writes_xdv() {
    let Some(font_dir) = math_font_dir() else {
        eprintln!("skipping: Latin Modern Math is not installed");
        return;
    };
    let dir = scratch("xdv");
    let tex = dir.join("math.tex");
    std::fs::write(&tex, document("latinmodern-math.otf")).expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "--personality",
        "xetex",
        "-T",
        "xdv",
        "--font-dir",
        font_dir.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let xdv = std::fs::read(dir.join("math.xdv")).expect("the XDV is there");
    assert_eq!(&xdv[..2], &[247, 7], "an XDV preamble");
    let log = std::fs::read_to_string(dir.join("math.log")).expect("the log is there");
    assert!(
        log.contains("[737280][456786][521666][524615][156959][902431][481034][0][356516]"),
        "{log}"
    );
}

#[cfg(feature = "pdf")]
#[test]
fn a_native_math_font_embeds_in_pdf() {
    let Some(font_dir) = math_font_dir() else {
        eprintln!("skipping: Latin Modern Math is not installed");
        return;
    };
    let dir = scratch("pdf");
    let tex = dir.join("math.tex");
    std::fs::write(&tex, document("latinmodern-math.otf")).expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "--personality",
        "xetex",
        "-T",
        "pdf",
        "--pdf-compress=off",
        "--font-dir",
        font_dir.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pdf =
        String::from_utf8_lossy(&std::fs::read(dir.join("math.pdf")).expect("the PDF is there"))
            .into_owned();
    let flat: String = pdf.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(flat.contains("/Subtype/Type0"), "{pdf}");
    assert!(flat.contains("/Encoding/Identity-H"), "{pdf}");
    assert!(flat.contains("/ToUnicode"), "{pdf}");
    assert!(flat.contains("LatinModernMath-Regular"), "{pdf}");
}
