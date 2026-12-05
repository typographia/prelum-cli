//! Parity: the port and `pdftex` on one document, command for command.
//!
//! `spec/ref/` says what `pdftex` does, and the tests in `crates/` say what
//! the port does.  This is the only test where the two meet: it runs both on
//! the same document and compares the page's instruction stream.  Without it
//! the reference models would be checked facts that nothing is measured
//! against.
//!
//! The document is the one the CLI test uses -- no format, every parameter
//! the paragraph breaker reads set explicitly -- because the port starts at
//! iniTeX and `pdftex` preloads plain.  What is compared is the page body:
//! the preamble carries a different comment and the `bop` carries the
//! location of the previous page, neither of which is the page.

use std::path::{Path, PathBuf};
use std::process::Command;

use prelum_refgate::{ops, pdftex};

/// cmr10.tfm and cmr10.pfb, from the reference tree.
fn fonts() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../refs/engines/texlive-source/texk/dvipdfm-x/tests");
    path.exists().then_some(path)
}

/// A directory of its own, emptied first.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prelum-parity-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

/// Everything the paragraph breaker and the writer read, set explicitly: the
/// port starts at iniTeX and `pdftex` preloads plain, so the document has to
/// be the only source of both.
const SETUP: &str = concat!(
    r"\hsize=100pt \parindent=0pt \vsize=200pt \topskip=10pt \maxdepth=5pt ",
    r"\baselineskip=0pt \lineskip=0pt \lineskiplimit=0pt \font\a=cmr10 ",
);

/// One document per mechanism the writer has: a paragraph, rules and a
/// raised box, centered leaders, kerns that go backwards, an hbox page, and
/// the nodes that draw nothing but must still be walked (whatsits, marks,
/// inserts, discretionaries) plus a vertical rule leader.
/// Each entry carries its own terminator, because the hbox page has nothing
/// in the page builder to fire with `\penalty-10000`.
const DOCUMENTS: &[(&str, &str)] = &[
    ("paragraph", r"\a office\par\penalty-10000\end"),
    (
        "rules",
        concat!(
            r"\hrule width 30pt height 2pt depth 1pt \vskip 3pt ",
            r"\hbox to 40pt{\a a\hfil b} \vskip 2pt ",
            r"\hbox{\a\raise 2pt\hbox{c}} \penalty-10000\end",
        ),
    ),
    (
        "leaders",
        r"\hbox to 30pt{\a a\cleaders\hbox{\a.}\hfil b}\penalty-10000\end",
    ),
    (
        "kerns",
        r"\hbox{\a a\kern -2pt b\kern 3pt c}\penalty-10000\end",
    ),
    ("hbox-page", r"\a\shipout\hbox{x}\end"),
    ("special", r"\hbox{\a a\special{hello}b}\penalty-10000\end"),
    (
        "vadjust",
        r"\a a\vadjust{\hbox{\a z}}b\par\penalty-10000\end",
    ),
    ("marks", r"\a a\mark{note}b\par\penalty-10000\end"),
    (
        "pages",
        r"\hbox{\a a}\penalty-10000\hbox{\a b}\penalty-10000\end",
    ),
    (
        "vleaders",
        concat!(
            r"\vbox to 20pt{\vskip 2pt\leaders\hrule height 2pt\vfil ",
            r"\hbox{\a x}}\penalty-10000\end",
        ),
    ),
    (
        "discretionary",
        r"\hbox{\a a\discretionary{-}{}{}b}\penalty-10000\end",
    ),
    (
        "kern-vlist",
        r"\vbox{\hbox{\a a}\kern 3pt\hbox{\a b}}\penalty-10000\end",
    ),
];

/// The same document for `pdftex`, with the three things plain does that the
/// port does not turned off: PDF output, the page number, and `\pagebody`.
fn reference_document(body: &str) -> String {
    format!("\\pdfoutput=0\\count0=0\\output={{\\shipout\\box255}}\n{SETUP}{body}\n")
}

/// Every page's commands, `bop` through `eop`, without byte offsets.
///
/// The offsets differ by construction -- the preamble comment is a different
/// length -- so the comparison is over what each command does, not where it
/// sits in the file.
fn pages(dvi: &[u8]) -> Vec<Vec<(u8, Option<i32>)>> {
    let ops = ops(dvi);
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(start) = ops[at..].iter().position(|op| op.name() == "bop") {
        let start = at + start;
        let end = start
            + ops[start..]
                .iter()
                .position(|op| op.name() == "eop")
                .expect("the page ends");
        out.push(
            ops[start..=end]
                .iter()
                .map(|op| (op.code, op.value))
                .collect(),
        );
        at = end + 1;
    }
    out
}

#[test]
fn the_port_writes_the_same_page_as_pdftex() {
    let Some(fonts) = fonts() else {
        return;
    };

    for (name, body) in DOCUMENTS {
        let Some(reference) = pdftex(&reference_document(body)).or_skip("pdftex") else {
            return;
        };
        let reference = reference.dvi.expect("pdftex wrote a DVI");

        let dir = scratch(name);
        let tex = dir.join(format!("{name}.tex"));
        std::fs::write(&tex, format!("{SETUP}{body}\n")).expect("the document is written");
        let run = Command::new(env!("CARGO_BIN_EXE_prelum"))
            .args([
                tex.to_str().expect("a path"),
                "-T",
                "dvi",
                "--font-dir",
                fonts.to_str().expect("a path"),
                "--output-directory",
                dir.to_str().expect("a path"),
            ])
            .output()
            .expect("the binary runs");
        assert_eq!(
            run.status.code(),
            Some(0),
            "{name}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        let port = std::fs::read(dir.join(format!("{name}.dvi"))).expect("the DVI is there");

        let port = pages(&port);
        let reference = pages(&reference);
        assert_eq!(
            port.len(),
            reference.len(),
            "{name}: the port wrote {} pages and pdftex {}",
            port.len(),
            reference.len()
        );
        for (number, (port, reference)) in port.iter().zip(&reference).enumerate() {
            assert_eq!(
                port.len(),
                reference.len(),
                "{name}: page {number}: the port wrote {} commands and pdftex {}\n\
                 port: {port:?}\nreference: {reference:?}",
                port.len(),
                reference.len()
            );
            for (at, (got, want)) in port.iter().zip(reference).enumerate() {
                assert_eq!(
                    got, want,
                    "{name}: page {number}, command {at} differs: the port wrote {got:?}, \
                     pdftex {want:?}\nport: {port:?}\nreference: {reference:?}"
                );
            }
        }
    }
}
