use std::path::PathBuf;
use std::process::Command;

#[cfg(feature = "pdf")]
fn has(text: &str, needle: &str) -> bool {
    let flat: String = text
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let wanted: String = needle
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    flat.contains(&wanted)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prelum-cli-pdf-{}-{name}", std::process::id()));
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

const RULE_PAGE: &str = r"\shipout\vbox{\hrule width 10pt}\end";

#[cfg(not(feature = "pdf"))]
#[test]
fn the_pdf_target_needs_the_feature() {
    let dir = scratch("no-feature");
    let tex = dir.join("page.tex");
    std::fs::write(&tex, RULE_PAGE).expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "pdf",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(out.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("`pdf` feature"), "{stderr}");
    assert!(!dir.join("page.pdf").exists());
}

#[cfg(feature = "pdf")]
#[test]
fn a_rule_document_becomes_a_pdf() {
    let dir = scratch("rule");
    let tex = dir.join("page.tex");
    std::fs::write(&tex, RULE_PAGE).expect("the document is written");
    let first = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "pdf",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let pdf = std::fs::read(dir.join("page.pdf")).expect("the PDF is there");
    assert!(pdf.starts_with(b"%PDF-1.7\n"));
    assert!(pdf.ends_with(b"%%EOF"));
    let text = String::from_utf8_lossy(&pdf);
    assert!(has(&text, "/Type /Catalog"));
    assert!(has(&text, "/Type /Pages"));
    assert!(has(&text, "/Count 1"));
    assert!(has(&text, "/Type /Page /Parent"));
    assert!(has(&text, "/Contents"));
    assert!(!text.contains("1 0 0 -1 0 "));
    assert!(text.contains(" re"));
    assert!(dir.join("page.log").exists());

    let copied = dir.join("copy.tex");
    std::fs::copy(&tex, &copied).expect("the source is copied");
    let second = prelum(&[
        copied.to_str().expect("a path"),
        "-T",
        "pdf",
        "--jobname",
        "again",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(second.status.code(), Some(0));
    let again = std::fs::read(dir.join("again.pdf")).expect("the second PDF is there");
    let original = dir.join("page.pdf");
    let named = prelum(&[
        copied.to_str().expect("a path"),
        "-T",
        "pdf",
        "-o",
        original.to_str().expect("a path"),
    ]);
    assert_eq!(named.status.code(), Some(0));
    let repeated = std::fs::read(&original).expect("the replaced PDF is there");
    assert_eq!(again, repeated);
}

#[cfg(feature = "pdf")]
#[test]
fn qpdf_accepts_a_cli_pdf_when_installed() {
    let dir = scratch("qpdf");
    let tex = dir.join("page.tex");
    std::fs::write(&tex, RULE_PAGE).expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "pdf",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(out.status.code(), Some(0));
    let pdf = dir.join("page.pdf");
    match Command::new("qpdf").arg("--check").arg(&pdf).output() {
        Ok(output) => assert!(
            output.status.success(),
            "qpdf --check failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("qpdf could not run: {error}"),
    }
}

#[cfg(feature = "pdf")]
#[test]
fn a_text_document_embeds_type1_and_extracts_text() {
    let root = PathBuf::from("/usr/share/texlive/texmf-dist");
    let tfm_dir = root.join("fonts/tfm/public/cm");
    let type1_dir = root.join("fonts/type1/public/amsfonts/cm");
    if !tfm_dir.join("cmr10.tfm").exists() || !type1_dir.join("cmr10.pfb").exists() {
        return;
    }
    let dir = scratch("text");
    let tex = dir.join("text.tex");
    std::fs::write(
        &tex,
        "\\hsize=200pt \\vsize=100pt \\font\\rm=cmr10 \\rm A B fi\\par\\end\n",
    )
    .expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "pdf",
        "--pdf-compress=off",
        "--font-dir",
        tfm_dir.to_str().expect("a path"),
        "--font-dir",
        type1_dir.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pdf = std::fs::read(dir.join("text.pdf")).expect("the PDF is there");
    let text = String::from_utf8_lossy(&pdf);
    assert!(has(&text, "/Subtype /Type1"), "the font is a Type 1 font");
    assert!(has(&text, "/FontFile"), "the program is embedded");
    let base_at = text
        .find("+CMR10")
        .expect("the program's name is used with a subset tag");
    let tag = &text.as_bytes()[base_at - 6..base_at];
    assert!(
        tag.iter().all(u8::is_ascii_uppercase),
        "a six-letter subset tag precedes the base name"
    );
    assert!(has(&text, "/BaseFont /"));
    assert!(has(&text, "/Encoding"));
    assert!(has(&text, "/Differences"));
    assert!(has(&text, "/Widths"));
    assert!(text.contains("BT\n"));
    assert!(text.contains(" TJ\n"));

    let copy = dir.join("copy.tex");
    std::fs::copy(&tex, &copy).expect("the source is copied");
    let second = prelum(&[
        copy.to_str().expect("a path"),
        "-T",
        "pdf",
        "--pdf-compress=off",
        "--font-dir",
        tfm_dir.to_str().expect("a path"),
        "--font-dir",
        type1_dir.to_str().expect("a path"),
        "--jobname",
        "again",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(second.status.code(), Some(0));
    assert_eq!(
        pdf,
        std::fs::read(dir.join("again.pdf")).expect("the second PDF is there"),
        "two runs embed the same font bytes"
    );

    let pdf_path = dir.join("text.pdf");
    match Command::new("pdftotext").arg(&pdf_path).arg("-").output() {
        Ok(output) => {
            assert!(
                output.status.success(),
                "pdftotext failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let extracted = String::from_utf8_lossy(&output.stdout);
            let compact: String = extracted.chars().filter(|character| !character.is_whitespace()).collect();
            assert!(compact.contains('A') && compact.contains('B'), "{extracted:?}");
            assert!(
                compact.contains("fi") || compact.contains('\u{fb01}'),
                "pdftotext lost the fi ligature: {extracted:?}"
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("pdftotext could not run: {error}"),
    }
    match Command::new("pdffonts").arg(&pdf_path).output() {
        Ok(output) => {
            assert!(
                output.status.success(),
                "pdffonts failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let fonts = String::from_utf8_lossy(&output.stdout);
            let row = fonts
                .lines()
                .find(|line| line.contains("CMR10"))
                .expect("pdffonts lists CMR10");
            assert!(row.contains("Type 1"), "{row}");
            assert!(row.contains("yes"), "the font is embedded: {row}");
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("pdffonts could not run: {error}"),
    }
}

#[cfg(feature = "pdf")]
#[test]
fn a_xetex_opentype_document_embeds_type0_and_extracts_text() {
    let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
        "../../../refs/engines/texlive-source/texk/dvisvgm/dvisvgm-src/tests/data",
    );
    if !font_dir.join("lmmono12-regular.otf").exists() {
        return;
    }
    let dir = scratch("opentype");
    let tex = dir.join("otf.tex");
    std::fs::write(
        &tex,
        "\\hsize=200pt \\vsize=100pt \\font\\f=\"[lmmono12-regular.otf]\" at 10pt \\f Afi\\par\\end\n",
    )
    .expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "pdf",
        "--pdf-compress=off",
        "--personality",
        "xetex",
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
    let pdf = std::fs::read(dir.join("otf.pdf")).expect("the PDF is there");
    let text = String::from_utf8_lossy(&pdf);
    assert!(has(&text, "/Subtype /Type0"), "the OpenType font is Type 0");
    assert!(has(&text, "/Encoding /Identity-H"));
    assert!(has(&text, "/Subtype /CIDFontType0"));
    assert!(has(&text, "/FontFile3"));
    assert!(has(&text, "/Subtype /OpenType"));
    assert!(has(&text, "/ToUnicode"));
    assert!(
        has(&text, "/BaseFont /") && text.contains("+LMMono12-Regular"),
        "the OpenType BaseFont carries its subset tag"
    );
    assert!(text.contains("BT\n"));
    assert!(text.contains(" TJ\n"));

    let pdf_path = dir.join("otf.pdf");
    match Command::new("pdftotext").arg(&pdf_path).arg("-").output() {
        Ok(output) => {
            assert!(
                output.status.success(),
                "pdftotext failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let extracted = String::from_utf8_lossy(&output.stdout);
            let compact: String = extracted
                .chars()
                .filter(|character| !character.is_whitespace())
                .collect();
            assert_eq!(compact, "Afi", "pdftotext reads the OpenType text: {extracted:?}");
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("pdftotext could not run: {error}"),
    }
    match Command::new("pdffonts").arg(&pdf_path).output() {
        Ok(output) => {
            assert!(
                output.status.success(),
                "pdffonts failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let fonts = String::from_utf8_lossy(&output.stdout);
            let row = fonts
                .lines()
                .find(|line| line.contains("LMMono12-Regular"))
                .expect("pdffonts lists the OpenType font");
            assert!(row.contains("CID Type 0C"), "{row}");
            assert!(
                row.matches("yes").count() >= 2,
                "embedded with a ToUnicode map: {row}"
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("pdffonts could not run: {error}"),
    }
}

#[cfg(feature = "pdf")]
fn many_rules_document() -> String {
    let mut document = String::from("\\shipout\\vbox{");
    for _ in 0..64 {
        document.push_str("\\hrule width 10pt\\vskip 1pt ");
    }
    document.push_str("}\\end");
    document
}

#[cfg(feature = "pdf")]
#[test]
fn pdf_compression_version_and_metadata_flags_are_wired() {
    let dir = scratch("options");
    let tex = dir.join("page.tex");
    std::fs::write(&tex, many_rules_document()).expect("the document is written");
    let source = tex.to_str().expect("a path");
    let out_dir = dir.to_str().expect("a path");

    let default = prelum(&[
        source,
        "-T",
        "pdf",
        "--jobname",
        "default",
        "--output-directory",
        out_dir,
    ]);
    assert_eq!(
        default.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&default.stderr)
    );
    let default_pdf = std::fs::read(dir.join("default.pdf")).expect("the default PDF is there");
    assert!(default_pdf.starts_with(b"%PDF-1.7\n"));
    let default_text = String::from_utf8_lossy(&default_pdf);
    assert!(
        has(&default_text, "/Filter /FlateDecode"),
        "the default PDF is compressed"
    );

    let on = prelum(&[
        source,
        "-T",
        "pdf",
        "--jobname",
        "on",
        "--pdf-compress=on",
        "--output-directory",
        out_dir,
    ]);
    assert_eq!(on.status.code(), Some(0));
    assert_eq!(
        std::fs::read(dir.join("on.pdf")).expect("the explicit-on PDF is there"),
        default_pdf,
        "--pdf-compress=on matches the default"
    );

    let off = prelum(&[
        source,
        "-T",
        "pdf",
        "--jobname",
        "off",
        "--pdf-compress=off",
        "--output-directory",
        out_dir,
    ]);
    assert_eq!(off.status.code(), Some(0));
    let off_pdf = std::fs::read(dir.join("off.pdf")).expect("the uncompressed PDF is there");
    assert!(off_pdf.starts_with(b"%PDF-1.7\n"));
    assert_ne!(off_pdf, default_pdf, "compression changes the PDF");
    let off_text = String::from_utf8_lossy(&off_pdf);
    assert!(
        !off_text.contains("/FlateDecode"),
        "the uncompressed PDF has no Flate streams"
    );
    assert!(
        off_text.contains(" re"),
        "the content stream is readable when uncompressed"
    );

    let alias = prelum(&[
        source,
        "-T",
        "pdf",
        "--jobname",
        "alias",
        "--no-compress-pdf",
        "--output-directory",
        out_dir,
    ]);
    assert_eq!(alias.status.code(), Some(0));
    assert_eq!(
        std::fs::read(dir.join("alias.pdf")).expect("the alias PDF is there"),
        off_pdf,
        "--no-compress-pdf matches --pdf-compress=off"
    );

    let old = prelum(&[
        source,
        "-T",
        "pdf",
        "--jobname",
        "v14",
        "--pdf-version=1.4",
        "--output-directory",
        out_dir,
    ]);
    assert_eq!(old.status.code(), Some(0));
    assert!(
        std::fs::read(dir.join("v14.pdf"))
            .expect("the 1.4 PDF is there")
            .starts_with(b"%PDF-1.4\n")
    );

    let modern = prelum(&[
        source,
        "-T",
        "pdf",
        "--jobname",
        "v20",
        "--pdf-version",
        "2.0",
        "--output-directory",
        out_dir,
    ]);
    assert_eq!(modern.status.code(), Some(0));
    assert!(
        std::fs::read(dir.join("v20.pdf"))
            .expect("the 2.0 PDF is there")
            .starts_with(b"%PDF-2.0\n")
    );

    let metadata = prelum(&[
        source,
        "-T",
        "pdf",
        "--jobname",
        "meta",
        "--pdf-title",
        "A Title",
        "--pdf-author=An Author",
        "--pdf-subject",
        "A Subject",
        "--pdf-keywords=alpha beta",
        "--pdf-creator",
        "Prelum CLI",
        "--pdf-language",
        "en-US",
        "--output-directory",
        out_dir,
    ]);
    assert_eq!(
        metadata.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&metadata.stderr)
    );
    let meta_pdf = std::fs::read(dir.join("meta.pdf")).expect("the metadata PDF is there");
    let meta_text = String::from_utf8_lossy(&meta_pdf);
    assert!(has(&meta_text, "/Title (A Title)"));
    assert!(has(&meta_text, "/Author (An Author)"));
    assert!(has(&meta_text, "/Subject (A Subject)"));
    assert!(has(&meta_text, "/Keywords (alpha beta)"));
    assert!(has(&meta_text, "/Creator (Prelum CLI)"));
    assert!(has(&meta_text, "/Lang (en-US)"));
}

#[cfg(feature = "pdf")]
#[test]
fn invalid_pdf_options_are_rejected() {
    let dir = scratch("invalid-options");
    let tex = dir.join("page.tex");
    std::fs::write(&tex, RULE_PAGE).expect("the document is written");
    let source = tex.to_str().expect("a path");
    let out_dir = dir.to_str().expect("a path");

    let cases: &[(&[&str], &str)] = &[
        (&["--pdf-compress=maybe"], "not on or off"),
        (&["--pdf-compress"], "needs a value"),
        (&["--pdf-compress="], "needs a non-empty value"),
        (&["--pdf-version=1.5"], "is not 1.4, 1.7 or 2.0"),
        (&["--pdf-version=9.9"], "is not 1.4, 1.7 or 2.0"),
        (&["--pdf-version"], "needs a value"),
        (&["--pdf-title"], "needs a value"),
        (&["--pdf-title="], "needs a non-empty value"),
        (&["--pdf-language=en_US"], "is not a language tag"),
        (&["--pdf-language"], "needs a value"),
        (&["--pdf-bogus"], "unknown option"),
    ];
    for (flags, needle) in cases {
        let mut args = vec![source, "-T", "pdf", "--output-directory", out_dir];
        args.extend_from_slice(flags);
        let out = prelum(&args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{flags:?} must be a usage error: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(needle),
            "{flags:?} diagnostic should contain {needle:?}: {stderr}"
        );
        assert!(!dir.join("page.pdf").exists(), "{flags:?} wrote a PDF");
    }
}

#[cfg(feature = "pdf")]
#[test]
fn non_ascii_metadata_is_encoded_as_utf16be() {
    let dir = scratch("utf16-metadata");
    let tex = dir.join("page.tex");
    std::fs::write(&tex, RULE_PAGE).expect("the document is written");
    let source = tex.to_str().expect("a path");
    let out_dir = dir.to_str().expect("a path");
    let out = prelum(&[
        source,
        "-T",
        "pdf",
        "--jobname",
        "utf16",
        "--pdf-compress=off",
        "--pdf-title",
        "Caf\u{e9} \u{4e2d}\u{6587}",
        "--pdf-author",
        "\u{00d3}rn",
        "--pdf-language",
        "fr-FR",
        "--output-directory",
        out_dir,
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pdf = std::fs::read(dir.join("utf16.pdf")).expect("the PDF is there");
    let text = String::from_utf8_lossy(&pdf);
    assert!(has(&text, "/Title <FEFF00430061006600E900204E2D6587>"));
    assert!(has(&text, "/Author <FEFF00D30072006E>"));
    assert!(has(&text, "/Lang (fr-FR)"));
}

#[cfg(feature = "pdf")]
#[test]
fn type1_widths_fill_unused_codes_from_tfm_metrics() {
    let root = PathBuf::from("/usr/share/texlive/texmf-dist");
    let tfm_dir = root.join("fonts/tfm/public/cm");
    let type1_dir = root.join("fonts/type1/public/amsfonts/cm");
    if !tfm_dir.join("cmr10.tfm").exists() || !type1_dir.join("cmr10.pfb").exists() {
        return;
    }
    let dir = scratch("widths");
    let tex = dir.join("widths.tex");
    std::fs::write(
        &tex,
        "\\hsize=200pt \\vsize=100pt \\font\\rm=cmr10 \\rm AC\\par\\end\n",
    )
    .expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "pdf",
        "--pdf-compress=off",
        "--font-dir",
        tfm_dir.to_str().expect("a path"),
        "--font-dir",
        type1_dir.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pdf = std::fs::read(dir.join("widths.pdf")).expect("the PDF is there");
    let text = String::from_utf8_lossy(&pdf);
    assert!(has(&text, "/FirstChar 65"), "only A and C are drawn");
    assert!(has(&text, "/LastChar 67"), "the range ends at C");
    assert!(
        has(&text, "/Widths [750 708.3 722.2]"),
        "B's unused width comes from the TFM, not the Type 1 program"
    );
}

#[cfg(feature = "pdf")]
#[test]
fn missing_character_warnings_do_not_fail_the_process() {
    let dir = scratch("missing-char");
    let tex = dir.join("warn.tex");
    std::fs::write(&tex, "\\tracinglostchars=1\\hbox{Hello}\\end\n")
        .expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "pdf",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Missing character"), "{stderr}");
    assert!(dir.join("warn.pdf").is_file());
}

#[cfg(feature = "pdf")]
#[test]
fn pdfobj_file_and_stream_objects_reach_the_pdf() {
    let dir = scratch("pdfobj");
    std::fs::write(dir.join("empty.bin"), b"").expect("empty fixture");
    std::fs::write(dir.join("noeol.bin"), b"NOEOL-MARKER").expect("noeol fixture");
    std::fs::write(dir.join("eol.bin"), b"WITHEOL-MARKER\n").expect("eol fixture");
    let binary: Vec<u8> = (0..=255u8).cycle().take(10_240).collect();
    std::fs::write(dir.join("data.bin"), &binary).expect("binary fixture");
    let tex = dir.join("obj.tex");
    std::fs::write(
        &tex,
        "\\pdfoutput=1\\pdfcompresslevel=0\
         \\pdfobj file{empty.bin}\
         \\pdfobj file{noeol.bin}\
         \\pdfobj file{eol.bin}\
         \\pdfobj stream file{data.bin}\
         Hello\\end\n",
    )
    .expect("the document is written");
    let out = prelum(&[
        tex.to_str().expect("a path"),
        "-T",
        "pdf",
        "--input-dir",
        dir.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pdf = std::fs::read(dir.join("obj.pdf")).expect("the PDF is there");
    let empty = b" 0 obj\nendobj\n";
    assert!(pdf.windows(empty.len()).any(|window| window == empty));
    assert!(pdf
        .windows(b"NOEOL-MARKER\nendobj\n".len())
        .any(|window| window == b"NOEOL-MARKER\nendobj\n"));
    assert!(pdf
        .windows(b"WITHEOL-MARKER\nendobj\n".len())
        .any(|window| window == b"WITHEOL-MARKER\nendobj\n"));
    assert!(pdf
        .windows(binary.len())
        .any(|window| window == binary.as_slice()));
}
