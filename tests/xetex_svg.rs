//! XeTeX OpenType documents through the default embedded SVG target.
//!
//! The embedded SVG writer has to handle native OpenType programs as well as
//! Type 1: a shaped text run becomes `<text>` with an embedded `@font-face`,
//! while a math run whose glyph ids have no characters is drawn as clean
//! outlines.

use std::path::PathBuf;
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "prelum-cli-xetex-svg-{}-{name}",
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

fn find_font(file: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(file))
        .find(|path| path.is_file())
}

fn latin_modern_dirs() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/usr/share/texmf/fonts/opentype/public/lm"),
        PathBuf::from("/usr/share/texlive/texmf-dist/fonts/opentype/public/lm"),
        PathBuf::from("/usr/local/texlive/texmf-dist/fonts/opentype/public/lm"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../refs/engines/tectonic/tests/assets"),
    ]
}

fn math_dirs() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/usr/share/texmf/fonts/opentype/public/lm-math"),
        PathBuf::from("/usr/share/texlive/texmf-dist/fonts/opentype/public/lm-math"),
        PathBuf::from("/usr/local/texlive/texmf-dist/fonts/opentype/public/lm-math"),
    ]
}

fn decode_base64(text: &str) -> Vec<u8> {
    fn value(byte: u8) -> u32 {
        match byte {
            b'A'..=b'Z' => u32::from(byte - b'A'),
            b'a'..=b'z' => u32::from(byte - b'a') + 26,
            b'0'..=b'9' => u32::from(byte - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        }
    }
    let mut out = Vec::new();
    for chunk in text.as_bytes().chunks(4) {
        let padding = chunk.iter().filter(|&&byte| byte == b'=').count();
        let mut word = 0u32;
        for &byte in chunk {
            word = (word << 6) | value(byte);
        }
        out.push((word >> 16) as u8);
        if chunk.len() - padding > 2 {
            out.push((word >> 8) as u8);
        }
        if chunk.len() - padding > 3 {
            out.push(word as u8);
        }
    }
    out
}

fn embedded_font(svg: &str) -> Vec<u8> {
    let marker = "src:url(data:font/otf;base64,";
    let start = svg.find(marker).expect("a font/otf data URI") + marker.len();
    let end = svg[start..]
        .find(") format(\"opentype\")")
        .expect("the opentype format")
        + start;
    decode_base64(&svg[start..end])
}

fn parses_as_xml(path: &PathBuf) -> bool {
    let parsed = Command::new("python3")
        .args([
            "-c",
            "import sys, xml.etree.ElementTree as ET; ET.parse(sys.argv[1])",
        ])
        .arg(path)
        .output();
    match parsed {
        Ok(output) => {
            assert!(
                output.status.success(),
                "XML parse failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => panic!("python3 could not run: {error}"),
    }
}

#[test]
fn a_xetex_opentype_text_document_embeds_its_font_in_default_svg() {
    let Some(font_path) = find_font("lmroman12-regular.otf", &latin_modern_dirs()) else {
        eprintln!("skipping: lmroman12-regular.otf is not installed");
        return;
    };
    let font_dir = font_path.parent().expect("a font directory");
    let dir = scratch("text");
    let tex = dir.join("doc.tex");
    std::fs::write(
        &tex,
        concat!(
            r"\hsize=200pt \parindent=0pt \vsize=200pt \topskip=10pt \maxdepth=5pt ",
            r#"\font\x="[lmroman12-regular.otf]" at 10pt \x Hello fi world\par\penalty-10000"#,
        ),
    )
    .expect("the document is written");
    let args = [
        tex.to_str().expect("a path"),
        "--personality",
        "xetex",
        "-T",
        "svg",
        "--font-dir",
        font_dir.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ];
    let out = prelum(&args);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let svg_path = dir.join("doc.svg");
    let svg = std::fs::read_to_string(&svg_path).expect("the SVG is there");
    assert!(svg.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
    assert!(svg.contains("<svg xmlns=\"http://www.w3.org/2000/svg\""), "{svg}");
    assert!(svg.contains("</svg>"), "{svg}");
    assert!(
        svg.contains(
            "@font-face{font-family:\"lmroman12-regular.otf\";src:url(data:font/otf;base64,"
        ),
        "{svg}"
    );
    assert!(svg.contains("format(\"opentype\")"), "{svg}");
    assert!(svg.contains(">Hello</text>"), "{svg}");
    assert!(svg.contains(">fi</text>"), "{svg}");
    assert_eq!(
        embedded_font(&svg),
        std::fs::read(&font_path).expect("the font is readable"),
        "the SVG embeds the whole OpenType program"
    );
    assert!(parses_as_xml(&svg_path), "valid XML");

    let out = prelum(&args);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        svg,
        std::fs::read_to_string(&svg_path).expect("the SVG is written again"),
        "two runs produce byte-identical SVG"
    );
}

#[test]
fn a_xetex_opentype_math_document_draws_outlines_in_default_svg() {
    let Some(font_path) = find_font("latinmodern-math.otf", &math_dirs()) else {
        eprintln!("skipping: latinmodern-math.otf is not installed");
        return;
    };
    let font_dir = font_path.parent().expect("a font directory");
    let dir = scratch("math");
    let tex = dir.join("math.tex");
    std::fs::write(
        &tex,
        concat!(
            r#"\font\m="[latinmodern-math.otf]" at 10pt "#,
            r"\textfont0=\m \textfont1=\m \textfont2=\m \textfont3=\m ",
            r"\scriptfont0=\m \scriptfont1=\m \scriptfont2=\m \scriptfont3=\m ",
            r"\scriptscriptfont0=\m \scriptscriptfont1=\m \scriptscriptfont2=\m \scriptscriptfont3=\m ",
            r"\hsize=200pt \parindent=0pt \vsize=200pt \topskip=10pt \maxdepth=5pt ",
            r"\setbox0=\hbox{$\displaystyle {a\over b}+x^2$} \shipout\vbox{\box0}\end",
        ),
    )
    .expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "--personality",
        "xetex",
        "-T",
        "svg",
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

    let svg_path = dir.join("math.svg");
    let svg = std::fs::read_to_string(&svg_path).expect("the SVG is there");
    assert!(svg.contains("<svg xmlns=\"http://www.w3.org/2000/svg\""), "{svg}");
    assert!(
        svg.contains(
            "@font-face{font-family:\"latinmodern-math.otf\";src:url(data:font/otf;base64,"
        ),
        "{svg}"
    );
    assert!(svg.contains("format(\"opentype\")"), "{svg}");
    assert!(!svg.contains("<text "), "math glyph ids are drawn as outlines: {svg}");
    assert!(svg.contains("<path id=\"g0-"), "{svg}");
    assert!(svg.contains("xlink:href=\"#g0-"), "{svg}");
    assert_eq!(
        embedded_font(&svg),
        std::fs::read(&font_path).expect("the font is readable"),
        "the SVG embeds the whole OpenType math program"
    );
    assert!(parses_as_xml(&svg_path), "valid XML");
}
