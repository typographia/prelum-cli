//! The plain-TeX byte gate: `plain.tex` → format → DVI.
//!
//! `docs/02-acceptance.md`'s byte-level table asks for `plain.tex` → DVI
//! byte-identical and `trip.tex` → DVI byte-identical.  This is the first
//! half: the port dumps a format from the installed `plain.tex`, sets a
//! document and writes the same DVI commands as `pdftex`, which is the
//! reference for plain TeX.  The comparison drops byte offsets and font
//! numbers, which follow from the preamble comment's length and the
//! format's allocation order (the same rule the article gate uses).
//!
//! Everything is skipped when the TeX Live tree or `pdftex` is absent.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const INPUTS: &[&str] = &["tex/plain/base", "tex/generic/hyphen"];

/// plain.tex preloads cmr9..cmr5, cmmi9..cmmi5, cmsy9..cmsy5, cmex9..cmex5,
/// cmbx9..cmbx5 and manfnt.
const FONTS: &[&str] = &["fonts/tfm/public/cm", "fonts/tfm/public/knuth-lib"];

fn texlive() -> Option<PathBuf> {
    let root = PathBuf::from("/usr/share/texlive/texmf-dist");
    root.join("tex/plain/base/plain.tex")
        .exists()
        .then_some(root)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prelum-plain-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn search(dirs: &[&str], root: &Path, flag: &str) -> Vec<String> {
    dirs.iter()
        .flat_map(|dir| {
            [
                flag.to_string(),
                root.join(dir).to_string_lossy().into_owned(),
            ]
        })
        .collect()
}

/// Tests run in parallel; the format is one file, so its build is serialized.
static FORMAT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The dumped plain format, built once and reused.
fn format(root: &Path) -> PathBuf {
    let _guard = FORMAT_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cache = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let format = cache.join("plain-driver.fmt");
    let plain = root.join("tex/plain/base/plain.tex");
    let newer = |than: &Path| {
        std::fs::metadata(than)
            .and_then(|file| file.modified())
            .ok()
    };
    let stale = match newer(&format) {
        None => true,
        Some(built) => [
            plain.clone(),
            std::env::current_exe().expect("the test binary"),
        ]
        .iter()
        .any(|source| newer(source).is_some_and(|source| source > built)),
    };
    if !stale {
        return format;
    }
    std::fs::create_dir_all(&cache).expect("the target directory");
    // plain.tex does not dump by itself: TeX Live builds plain.fmt with
    // `tex -ini plain \dump`.  A driver supplies the `\input` and the dump.
    let driver = cache.join("plain-driver.tex");
    std::fs::write(&driver, b"\\input plain\n\\dump\n").expect("the driver is written");

    let mut command = Command::new(env!("CARGO_BIN_EXE_prelum"));
    command
        .arg("-ini")
        .arg(&driver)
        .args(["--output-directory", &cache.to_string_lossy()]);
    command.args(search(INPUTS, root, "--input-dir"));
    command.args(search(FONTS, root, "--font-dir"));
    command.args(["--input-dir", &cache.to_string_lossy()]);
    let run = command.output().expect("the binary runs");
    assert!(
        run.status.success(),
        "the plain format does not build: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(format.exists(), "\\dump wrote no plain format");
    format
}

/// Every page's commands, `bop` through `eop`, without byte offsets.
fn commands(dvi: &Path) -> Vec<String> {
    let run = Command::new("dvitype")
        .arg(dvi)
        .stderr(Stdio::null())
        .output()
        .expect("dvitype runs");
    assert!(run.status.success(), "dvitype rejects {}", dvi.display());
    String::from_utf8_lossy(&run.stdout)
        .lines()
        .filter_map(|line| {
            let (offset, rest) = line.split_once(": ")?;
            offset.parse::<u32>().ok()?;
            Some(normalize(rest))
        })
        .collect()
}

fn normalize(line: &str) -> String {
    if let Some(rest) = line.strip_prefix("fntdef") {
        let rest = rest.split_once(' ').map_or(rest, |(_, tail)| tail);
        let name = rest.split_once(": ").map_or(rest, |(_, tail)| tail);
        return format!("fntdef N: {name}");
    }
    if let Some(rest) = line.strip_prefix("fntnum") {
        let name = rest.split_once(' ').map_or("", |(_, tail)| tail);
        return format!("fntnumN {name}");
    }
    line.to_string()
}

/// Run the port on one document and return the DVI's path.
fn port_dvi(name: &str, body: &str, root: &Path, dir: &Path, format: &Path) -> PathBuf {
    let tex = dir.join(format!("{name}.tex"));
    std::fs::write(&tex, body).expect("the document is written");
    let mut command = Command::new(env!("CARGO_BIN_EXE_prelum"));
    command
        .arg(&tex)
        .args(["-T", "dvi", "--output-directory"])
        .arg(dir)
        .args(["--format"])
        .arg(format);
    command.args(search(INPUTS, root, "--input-dir"));
    command.args(search(FONTS, root, "--font-dir"));
    let run = command.output().expect("the binary runs");
    assert_eq!(
        run.status.code(),
        Some(0),
        "{name}: the port failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    dir.join(format!("{name}.dvi"))
}

const DOCUMENTS: &[(&str, &str)] = &[
    ("hello", "Hello, world.\n\\bye\n"),
    (
        "paragraph",
        concat!(
            "A paragraph with {\\bf bold} and {\\it italic} words, and a\n",
            "second line that wraps because the measure is narrow.\n",
            "\\bye\n",
        ),
    ),
    (
        "glue",
        "A\\hskip 1em plus 2pt minus 3pt B\\par\n\\vskip 10pt\nC\\hfil D\n\\bye\n",
    ),
    (
        "items",
        "\\item{A} one\n\\item{B} two\n\\bye\n",
    ),
    (
        // e-TeX's last-line adjustment: the parfillskip widens so the last
        // line inherits the previous line's stretch (etex.ch:6220).
        "lastlinefit",
        "\\hsize=120pt \\parindent=0pt \\lastlinefit=1000\n\
         AAA BBB CCC DDD EEE FFF GGG HHH III\\par\n\\bye\n",
    ),
    (
        // Hyphenation across a kerning pair: cmr10 kerns n-t, and the
        // discretionary at "an-t" must sit before that kern so the break
        // line has no kern (tex.web:17682).
        "hyphenkern",
        "\\hsize=205pt \\parindent=2em\n\
         alpha tau omega pi omega lambda mu antidisestablishment epsilon\\par\n\\bye\n",
    ),
    (
        // The emergency pass: with \emergencystretch the final pass must
        // keep the last active node alive with artificial demerits, even
        // when its badness is infinite (tex.web:16769), or a forced break
        // disappears and the paragraph is set as one overfull line.
        "emergency",
        "\\hsize=165pt \\parindent=1em \\emergencystretch=3em\n\
         the tau antidisestablishment four omega ten\\break efficient xi lazy mu\\par\n\\bye\n",
    ),
    (
        // A \chardef character at the start of a paragraph starts it, as a
        // character token does (tex.web:21100).
        "chardef",
        "\\hsize=80pt {\\ss strasse} alpha beta gamma delta epsilon zeta eta theta iota\\par\n\\bye\n",
    ),
    (
        // TeX reconstitutes a hyphenated word, so the unbroken word keeps
        // the ligature across the point (tex.web:17787).
        "reconstitute",
        "\\hsize=200pt \\pretolerance=-1\n\
         alpha office waffle efficient difficult antidisestablishment\\par\n\\bye\n",
    ),
    (
        // Leaders of both kinds, a running \vbox, a rule, \vcenter and the
        // math style selectors.
        "leaders",
        "\\setbox0=\\hbox to 5em{\\cleaders\\hbox{a}\\hfil}\\box0\\par\n\
         \\setbox0=\\hbox to 5em{\\xleaders\\hbox{ab}\\hfil}\\box0\\par\n\
         \\setbox0=\\vbox to 3em{\\vfil\\hbox{a}}\\box0\\par\n\
         \\hrule height 2pt width 3em\\par\n\\vskip 2pt\n\
         \\setbox0=\\hbox{$\\vcenter{\\hbox{a}\\hbox{b}}$}\\box0\\par\n\
         $\\mathchoice{D}{T}{S}{SS}$\\par\n$\\displaystyle a\\over b$\\par\n\\bye\n",
    ),
    (
        // An alignment with a \noalign row.
        "align",
        "\\tabskip=1em \\halign{&\\hfil#\\cr a&b\\cr \\noalign{\\vskip 2pt} c&d\\cr}\n\\bye\n",
    ),
    (
        // Its transposed form.
        "valign",
        "\\valign{&\\vfil#\\cr a&b\\cr}\n\\bye\n",
    ),
    (
        // The tabskip before the first column is part of the prototype: a
        // \valign after a \halign measures its columns with all the skips.
        "valign-tabskip",
        "\\tabskip=1em\n\\halign{&\\hfil#\\cr a&b\\cr \\noalign{\\vskip 2pt} c&d\\cr}\n\\vskip 3pt\n\\valign{&\\vfil#\\cr a&b\\cr}\n\\bye\n",
    ),
    (
        // \span/\omit in a \halign, and a two-row \valign with a strut and
        // stretchable tabskip.
        "alignspan",
        "\\tabskip=1em \\halign{&#\\hfil\\cr\\omit\\span\\omit\\hfil x\\hfil\\cr a&b\\cr}\\par\n\
         \\tabskip=0pt plus 1em \\valign{&\\vfil#\\cr a&b\\cr c&\\vrule height 5pt depth 2pt\\cr}\\par\n\\bye\n",
    ),
    (
        // An insertion in a vbox.
        "insert",
        "\\setbox0=\\vbox{\\insert0{\\vskip 1pt}Y}\\box0\\par\n\\bye\n",
    ),
    (
        // A mark with expanded text, a \vadjust in a paragraph, a \vtop and
        // a \leaders rule.
        "markadj",
        "A\\mark{X}B\\par\nC\\vadjust{\\vskip 2pt}D\\par\n\
         \\setbox0=\\vtop{\\hbox{a}\\hbox{b}}\\box0\\par\n\
         \\setbox0=\\hbox to 3em{\\leaders\\hrule height 1pt\\hfil}\\box0\\par\n\\bye\n",
    ),
    (
        // \pdfprimitive runs the primitive meaning of a name, whatever it
        // is currently defined to be (pdftex web, line 6872).
        "pdfprimitive",
        "\\def\\hskip{macro}\nA\\hskip B\\par\nA\\pdfprimitive\\hskip 1em B\\par\n\
         \\def\\string{s}\\message{[\\pdfprimitive\\string X]}\\par\n\\bye\n",
    ),
    (
        // The hyphen comes from the word's own font; a \tt word must not
        // take the paragraph's \rm hyphen (tex.web:17558).
        "tthyph",
        "\\hsize=60pt \\pretolerance=-1 a {\\tt typewriter} omega\\par\n\\bye\n",
    ),
    (
        "vsplit",
        "\\setbox0=\\vbox{\\hbox{A}\\vskip2pt\\hbox{B}\\vskip2pt\\hbox{C}}\n\
         \\setbox2=\\vsplit0 to 10pt\n\\box2\n\\box0\n\\bye\n",
    ),
    (
        // e-TeX's saved discards: the page's leading \vskip is kept by
        // \savingvdiscards and \pagediscards puts it back after the box
        // (etex.ch:6301).
        "pagediscards",
        "\\savingvdiscards=1 \\vskip20pt \\hbox{a}\\pagediscards \\hbox{b}\\par\n\\bye\n",
    ),
    (
        // The same for \vsplit: pruning the remainder's leading skip saves
        // it for \splitdiscards.
        "splitdiscards",
        "\\savingvdiscards=1 \\setbox0=\\vbox{\\vskip3pt\\hbox{a}\\vskip4pt\\hbox{b}}\n\
         \\setbox2=\\vsplit0 to 10pt \\box2 \\splitdiscards \\hbox{c}\\par\n\\bye\n",
    ),
    (
        // An inner \lastbox takes the paragraph-free box the \vbox holds,
        // and \box1 puts it back; \global makes the register assignment
        // survive the vbox's group.
        "lastbox",
        "\\setbox0=\\vbox{\\hbox{a}\\global\\setbox1=\\lastbox\\box1}\\box0\\par\n\\bye\n",
    ),
];

/// Compare one document with pdftex, command for command.
fn compare_document(root: &Path, name: &str, body: &str) {
    let format = format(root);
    let dir = scratch(name);
    let dvi = port_dvi(name, body, root, &dir, &format);

    let reference = Command::new("pdftex")
        .current_dir(&dir)
        .args([
            "-interaction=batchmode",
            "-output-format=dvi",
            "-jobname=reference",
            &format!("{name}.tex"),
        ])
        .output()
        .expect("pdftex runs");
    assert!(
        reference.status.success(),
        "{name}: pdftex failed: {}",
        String::from_utf8_lossy(&reference.stdout)
    );

    let port = commands(&dvi);
    let reference = commands(&dir.join("reference.dvi"));
    assert_same_commands(name, &port, &reference);
}

/// Compare two command lists, with the diff in the failure message.
fn assert_same_commands(name: &str, port: &[String], reference: &[String]) {
    assert!(!port.is_empty(), "{name}: the port wrote no page");
    assert_eq!(
        port.len(),
        reference.len(),
        "{name}: the port wrote {} commands and pdftex {}\n\
         port: {port:#?}\nreference: {reference:#?}",
        port.len(),
        reference.len()
    );
    for (at, (got, want)) in port.iter().zip(reference).enumerate() {
        assert_eq!(
            got, want,
            "{name}: command {at} differs\nport: {port:#?}\nreference: {reference:#?}"
        );
    }
}

#[test]
fn a_plain_document_sets_the_same_page_as_pdftex() {
    let Some(root) = texlive() else {
        return;
    };
    if Command::new("pdftex").arg("--version").output().is_err() {
        return;
    }
    for (name, body) in DOCUMENTS {
        compare_document(&root, name, body);
    }
}

/// A display formula with limits: `\sum_{i=1}^n` in display style places
/// the limits above and below the operator.
#[test]
fn a_display_with_limits_sets_the_same_page_as_pdftex() {
    let Some(root) = texlive() else {
        return;
    };
    if Command::new("pdftex").arg("--version").output().is_err() {
        return;
    }
    compare_document(
        &root,
        "math",
        "Inline $x^2+y^2=z^2$ and display $$\\sum_{i=1}^n i = {n(n+1)\\over2}$$\n\\bye\n",
    );
}

/// `\lastbox` on the page is refused, and both engines say so: the document
/// is an error in either.  The DVI they still write has to agree, because
/// the refusal must leave the page it could not take from alone
/// (tex.web:20970).
#[test]
fn a_refused_page_lastbox_sets_the_same_page_as_pdftex() {
    let Some(root) = texlive() else {
        return;
    };
    if Command::new("pdftex").arg("--version").output().is_err() {
        return;
    }
    let format = format(&root);
    let name = "refused-lastbox";
    let dir = scratch(name);
    let tex = dir.join("refused.tex");
    std::fs::write(
        &tex,
        "\\setbox0=\\hbox{a}\\hbox{b}\\setbox1=\\lastbox\\box1\\box0\\par\n\\bye\n",
    )
    .expect("the document is written");
    let mut command = Command::new(env!("CARGO_BIN_EXE_prelum"));
    command
        .arg(&tex)
        .args(["-T", "dvi", "--output-directory"])
        .arg(&dir)
        .args(["--format"])
        .arg(&format);
    command.args(search(INPUTS, &root, "--input-dir"));
    command.args(search(FONTS, &root, "--font-dir"));
    let run = command.output().expect("the binary runs");
    assert_eq!(
        run.status.code(),
        Some(1),
        "the refused \\lastbox is an error: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    let reference = Command::new("pdftex")
        .current_dir(&dir)
        .args([
            "-interaction=batchmode",
            "-output-format=dvi",
            "-jobname=reference",
            "refused.tex",
        ])
        .output()
        .expect("pdftex runs");
    assert_eq!(
        reference.status.code(),
        Some(1),
        "pdftex diagnoses the same document"
    );
    assert_same_commands(
        name,
        &commands(&dir.join("refused.dvi")),
        &commands(&dir.join("reference.dvi")),
    );
}

/// A format with e-TeX's `\savinghyphcodes` set when `\patterns` runs: the
/// saved `\lccode` values say `a` is `a`, while the format's current ones
/// say it is no letter.  pdftex only enables e-TeX in a format built in
/// extended mode (the `*` argument that `fmtutil` passes), so the two
/// drivers differ.
fn savinghyphcodes_formats(root: &Path) -> (PathBuf, PathBuf) {
    let ours = scratch("savinghyphcodes-port");
    let theirs = scratch("savinghyphcodes-pdftex");

    let driver = ours.join("saving.tex");
    std::fs::write(
        &driver,
        "\\input plain\n\\savinghyphcodes=1 \\lccode`a=`a \\patterns{a1a} \\lccode`a=0\n\\dump\n",
    )
    .expect("the port's driver is written");
    let mut command = Command::new(env!("CARGO_BIN_EXE_prelum"));
    command
        .arg("-ini")
        .arg(&driver)
        .args(["--output-directory", &ours.to_string_lossy()]);
    command.args(search(INPUTS, root, "--input-dir"));
    command.args(search(FONTS, root, "--font-dir"));
    let run = command.output().expect("the binary runs");
    assert!(
        run.status.success(),
        "the port did not dump the format: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    let driver = theirs.join("saving.tex");
    std::fs::write(
        &driver,
        concat!(
            "\\input pdftexconfig.tex\n\\input etex.src\n\\input pdftexmagfix.tex\n",
            "\\savinghyphcodes=1 \\lccode`a=`a \\patterns{a1a} \\lccode`a=0\n\\dump\n",
        ),
    )
    .expect("pdftex's driver is written");
    let run = Command::new("pdftex")
        .current_dir(&theirs)
        .args(["-ini", "-interaction=batchmode", "*saving.tex"])
        .output()
        .expect("pdftex runs");
    assert!(
        run.status.success(),
        "pdftex did not dump the format: {}",
        String::from_utf8_lossy(&run.stdout)
    );

    let ours = ours.join("saving.fmt");
    let theirs = theirs.join("saving.fmt");
    assert!(ours.exists() && theirs.exists(), "both formats were dumped");
    (ours, theirs)
}

/// With `\savinghyphcodes`, a document hyphenates with the codes its format
/// saved even after `\lccode` changed; both engines must break the same
/// words with the same hyphens (etex.ch:6289).
#[test]
fn a_dumped_savinghyphcodes_format_sets_the_same_page_as_pdftex() {
    let Some(root) = texlive() else {
        return;
    };
    if Command::new("pdftex").arg("--version").output().is_err() {
        return;
    }
    let (our_format, their_format) = savinghyphcodes_formats(&root);
    let body = "\\lefthyphenmin=1 \\righthyphenmin=1 \\pretolerance=-1 \\tolerance=10000\n\
                \\hsize=60pt \\parindent=0pt aaaa aaaa aaaa\\par\n\\bye\n";

    let our_dir = scratch("savinghyphcodes-doc");
    let tex = our_dir.join("saving.tex");
    std::fs::write(&tex, body).expect("the document is written");
    let mut command = Command::new(env!("CARGO_BIN_EXE_prelum"));
    command
        .arg(&tex)
        .args(["-T", "dvi", "--output-directory"])
        .arg(&our_dir)
        .args(["--format"])
        .arg(&our_format);
    command.args(search(INPUTS, &root, "--input-dir"));
    command.args(search(FONTS, &root, "--font-dir"));
    let run = command.output().expect("the binary runs");
    assert_eq!(
        run.status.code(),
        Some(0),
        "the port failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    let their_dir = scratch("savinghyphcodes-ref");
    std::fs::write(their_dir.join("saving.tex"), body).expect("the document is written");
    let run = Command::new("pdftex")
        .current_dir(&their_dir)
        .args([
            "-interaction=batchmode",
            "-output-format=dvi",
            &format!("-fmt={}", their_format.display()),
            "saving.tex",
        ])
        .output()
        .expect("pdftex runs");
    assert!(
        run.status.success(),
        "pdftex failed: {}",
        String::from_utf8_lossy(&run.stdout)
    );

    assert_same_commands(
        "savinghyphcodes",
        &commands(&our_dir.join("saving.dvi")),
        &commands(&their_dir.join("saving.dvi")),
    );
}
