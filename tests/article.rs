//! The article gate: `\documentclass{article}` from source to DVI.
//!
//! This is the M4 exit criterion, as far as one document can be: the port
//! dumps a format from the LaTeX sources, loads it, sets a document, and
//! writes the same DVI as `pdflatex -output-format=dvi`.  What is compared
//! is every command and operand; byte offsets and font numbers are not,
//! because they follow from the preamble comment's length and from the
//! order the format happened to allocate fonts in.
//!
//! The format takes forty seconds to dump in a debug build, so it is built
//! once into the target directory and reused.  Delete that file to force a
//! rebuild.
//!
//! Everything here is skipped when the TeX Live tree or `pdflatex` is
//! absent: the test is a gate, not a dependency.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The directories the LaTeX sources live in, in the order they are added
/// to the search path.
const INPUTS: &[&str] = &[
    "tex/latex/base",
    "tex/latex/l3kernel",
    "tex/latex/l3backend",
    "tex/generic/unicode-data",
    "tex/generic/hyphen",
    // `glyphtounicode.tex`, loaded by latex.ltx when \pdfglyphtounicode exists.
    "tex/generic/pdftex",
    // The colour package, which picks its driver through color.cfg.
    "tex/latex/graphics",
    "tex/latex/graphics-cfg",
    "tex/latex/graphics-def",
    "tex/latex/xcolor",
    // amsmath's align, which builds its preamble through \span.
    "tex/latex/amsmath",
    "tex/latex/amsfonts",
    // The pgf system, which TikZ is built on.
    "tex/generic/pgf/utilities",
    "tex/generic/pgf/math",
    "tex/generic/pgf/systemlayer",
    "tex/generic/pgf/basiclayer",
    "tex/generic/pgf/frontendlayer",
    "tex/generic/pgf/frontendlayer/tikz",
    "tex/generic/pgf/frontendlayer/tikz/libraries",
    "tex/generic/pgf/modules",
    "tex/generic/pgf/libraries",
    "tex/latex/pgf/frontendlayer",
    "tex/latex/pgf/basiclayer",
    "tex/latex/pgf/systemlayer",
    "tex/latex/pgf/utilities",
    "tex/latex/pgf/math",
    "tex/latex/pgf/compatibility",
    "tex/latex/amsmath",
    "tex/latex/amsfonts",
    "tex/latex/tools",
];

/// The metric files a LaTeX document asks for.
const FONTS: &[&str] = &[
    "fonts/tfm/public/cm",
    "fonts/tfm/public/latex-fonts",
    // The T1 fonts LaTeX probes for at \begin{document}.
    "fonts/tfm/jknappen/ec",
    // amsmath's cmex7 and the AMS symbol fonts.
    "fonts/tfm/public/amsfonts/cmextra",
    "fonts/tfm/public/amsfonts/symbols",
];

/// Where the TeX Live tree is, if it is anywhere.
fn texlive() -> Option<PathBuf> {
    let root = PathBuf::from("/usr/share/texlive/texmf-dist");
    let latex = root.join("tex/latex/base/latex.ltx");
    latex.exists().then_some(root)
}

/// A directory of its own, emptied first.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prelum-article-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

/// The argument that puts a tree directory on the search path.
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

/// The dumped format, built once and then reused.
///
/// The cache is rebuilt when either source changes: `latex.ltx`, and the
/// test binary, which changes whenever the engine does.  A format is a
/// memory image, so an engine that grew a primitive cannot read an older
/// one -- `prelum-format` refuses it by hash, and this rebuilds it instead
/// of failing.
fn format(root: &Path) -> PathBuf {
    let cache = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let format = cache.join("latex.fmt");
    let latex = root.join("tex/latex/base/latex.ltx");
    let newer = |than: &Path| {
        std::fs::metadata(than)
            .and_then(|file| file.modified())
            .ok()
    };
    let built = newer(&format);
    let stale = match built {
        None => true,
        Some(built) => [
            latex.clone(),
            std::env::current_exe().expect("the test binary"),
        ]
        .iter()
        .any(|source| newer(source).is_some_and(|source| source > built)),
    };
    if !stale {
        return format;
    }
    std::fs::create_dir_all(&cache).expect("the target directory");

    let mut command = Command::new(env!("CARGO_BIN_EXE_prelum"));
    command
        .arg("-ini")
        .arg(&latex)
        .args(["--output-directory", &cache.to_string_lossy()]);
    command.args(search(INPUTS, root, "--input-dir"));
    command.args(search(FONTS, root, "--font-dir"));
    let run = command.output().expect("the binary runs");
    assert!(
        run.status.success(),
        "the format does not build: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(format.exists(), "\\dump wrote no format");
    format
}

/// Every page's commands, `bop` through `eop`, without byte offsets.
///
/// dvitype prints one line per command with the byte offset first; the
/// offsets differ between the two writers because the preamble comment is a
/// different length, so they are stripped.  Font numbers are replaced with
/// `N` for the same reason: the format allocates them in its own order.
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

/// Replace the things that are allowed to differ.
fn normalize(line: &str) -> String {
    if let Some(rest) = line.strip_prefix("fntdef") {
        // `fntdef1 31: cmr10` -- the width of the id varies with the opcode.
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

/// The documents the gate runs.  `hello` is the smallest one that can be
/// called a LaTeX document; `article` adds the machinery a real one uses --
/// a section heading, a font change and a list, which between them need
/// `\parshape`, `\hangindent` and the group stack.
const DOCUMENTS: &[(&str, &str)] = &[
    (
        "hello",
        "\\documentclass{article}\n\\begin{document}\nHello, world.\n\\end{document}\n",
    ),
    (
        "article",
        concat!(
            "\\documentclass{article}\n\\begin{document}\n",
            "\\section{Introduction}\n",
            "Hello, \\textbf{world}.\n",
            "\\begin{itemize}\n\\item One\n\\item Two\n\\end{itemize}\n",
            "\\end{document}\n",
        ),
    ),
    (
        "lists",
        concat!(
            "\\documentclass{article}\n\\begin{document}\n",
            "\\begin{quote}\nA quotation.\\end{quote}\n",
            "\\begin{enumerate}\n\\item One\n\\item Two\n\\end{enumerate}\n",
            "\\begin{description}\n\\item[Term] Its meaning.\n\\end{description}\n",
            "\\end{document}\n",
        ),
    ),
    (
        "pages",
        concat!(
            "\\documentclass{article}\n\\begin{document}\n",
            "First page.\n\\newpage\n",
            "Second page.\n",
            "\\end{document}\n",
        ),
    ),
    (
        // `\footnote`: an insertion.  The note's material goes into
        // `\footins`, the page's goal shrinks by `\skip\footins`, and the
        // output routine splits the box when it does not fit -- the gate on
        // the insert arithmetic and on the page builder's held-over list.
        "footnote",
        concat!(
            "\\documentclass{article}\n\\begin{document}\n",
            "Some text\\footnote{A note in the margin.} and more.\n",
            "Another line\\footnote{A second note.}\\par\n",
            "\\end{document}\n",
        ),
    ),
    (
        "verb",
        concat!(
            "\\documentclass{article}\n\\begin{document}\n",
            "Some \\verb|verbatim & text| here.\n",
            "\\end{document}\n",
        ),
    ),
    (
        "active",
        concat!(
            "\\documentclass{article}\n\\begin{document}\n",
            "The space is~unbreakable and \\verb|~| is a character.\n",
            "\\end{document}\n",
        ),
    ),
    (
        // A formula: the paragraph is interrupted, the mlist is set with the
        // math fonts, and the text resumes after it.
        "math",
        concat!(
            "\\documentclass{article}\n\\begin{document}\n",
            "Inline $a+b$ and $\\frac{a}{b}$ and $\\sqrt{x}$.\n",
            "$$\\int_0^1 x^2\\,dx = \\frac{1}{3}$$\n",
            "\\end{document}\n",
        ),
    ),
    (
        // The `equation` and `displaymath` environments: numbered and
        // unnumbered displays, built by the kernel's list machinery around
        // the same `$$` this file already gates.
        "equation",
        concat!(
            "\\documentclass{article}\n\\begin{document}\n",
            "\\begin{equation} E = mc^2 \\end{equation}\n",
            "\\begin{displaymath} x^2 + y^2 = z^2 \\end{displaymath}\n",
            "\\end{document}\n",
        ),
    ),
    (
        // `eqnarray`: a display built on `\halign`, with the row separator
        // and the counter assignments the environment puts around it.
        "eqnarray",
        concat!(
            "\\documentclass{article}\n\\begin{document}\n",
            "\\begin{eqnarray} a &=& b+c \\\\ c &=& d \\end{eqnarray}\n",
            "\\begin{eqnarray*} x &=& y \\end{eqnarray*}\n",
            "\\end{document}\n",
        ),
    ),
    (
        // amsmath's `align`: the package builds the alignment preamble from
        // a macro inserted with `\span`, so the preamble scanner has to
        // expand through it.
        "amsmath",
        concat!(
            "\\documentclass{article}\n",
            "\\usepackage{amsmath}\n",
            "\\begin{document}\n",
            "\\begin{align} a &= b+c \\\\ d &= e \\end{align}\n",
            "\\begin{gather} x = 1 \\\\ y = 2 \\end{gather}\n",
            "\\begin{equation}\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}\\end{equation}\n",
            "\\end{document}\n",
        ),
    ),
    (
        // Delimiters and scripts: `\\delimiter` as a formula's character
        // takes its small variant (tex.web:21941), a superscript on a
        // character with an italic correction takes the parameters'
        // minimum (tex.web:14890), and a combined sub/superscript takes
        // the superscript's minimum before the clearance (tex.web:14928).
        "mathscripts",
        concat!(
            "\\documentclass{article}\n\\begin{document}\n",
            "Delimiters $\\langle x\\rangle$ and $\\lfloor y\\rfloor$.\n",
            "Scripts $C'$, $C^2$, $c_3^n$, $A^2$ and $\\sum_{i=1}^n i$.\n",
            "\\end{document}\n",
        ),
    ),
    (
        // LaTeX's `array`: the kernel's \@mkpream builds the templates,
        // \\ with an optional height runs a strut through \@xargarraycr,
        // and the cells are formulas, so a rule in one has to join the mlist.
        // \hline's | rules need every cell to take the row's height and
        // depth; an array inside `align` needs its braced group kept.
        "array",
        concat!(
            "\\documentclass{article}\n",
            "\\usepackage{amsmath}\n",
            "\\begin{document}\n",
            "$\\begin{array}{cc} a & b \\\\ c & d \\end{array}$\n",
            "$\\begin{array}{cc} a & b \\\\[1ex] c & d \\end{array}$\n",
            "$\\begin{array}{|c|c|} a & b \\\\ \\hline c & d \\end{array}$\n",
            "$\\begin{array}{c@{}c} a & b \\\\ c & d \\end{array}$\n",
            "$\\begin{array}{cc} \\multicolumn{2}{c}{ab} \\\\ c & d \\end{array}$\n",
            "$\\left\\{ \\begin{array}{cc} a & b \\\\ c & d \\end{array} \\right.$\n",
            "\\begin{equation}\\begin{array}{p{1cm}c} a & b \\\\ c & d \\end{array}\\end{equation}\n",
            "\\begin{align} \\begin{array}{cc} a & b \\\\ c & d \\end{array} &= e \\end{align}\n",
            "\\end{document}\n",
        ),
    ),
    (
        // e-TeX's `\middle`: one more delimiter inside a `\left`/`\right`
        // pair, sized with the pair.
        "middle",
        concat!(
            "\\documentclass{article}\n",
            "\\begin{document}\n",
            "$\\left( a \\middle| b \\right)$\n",
            "$\\left\\{ x \\middle| y \\middle/ z \\right\\}$\n",
            "\\end{document}\n",
        ),
    ),
    (
        // The space factor: LaTeX's \nonfrenchspacing widens the space after
        // `.` `!` `?` and `:`, a capital is 999 so `U.S.A.` does not, and
        // \frenchspacing puts every space back at 1000.
        "spacing",
        concat!(
            "\\documentclass{article}\n",
            "\\begin{document}\n",
            "A sentence. Another one! Does it work? Yes: it does; really, yes.\n",
            "U.S.A. is here, and so is e.g. this.\n",
            "{\\frenchspacing A sentence. Another one!} Back to normal. Here.\n",
            "\\end{document}\n",
        ),
    ),
    (
        // Text accents through `\accent`: LaTeX's `\'`, `\"`, `\c` and the
        // rest build a kern pair around the accent character and lift it to
        // the font's x-height.
        "accents",
        concat!(
            "\\documentclass{article}\n",
            "\\begin{document}\n",
            "Accents, \\'e \\\"o \\c{c} \\v{s} \\v{c} \\'{\\i} \\^A \\~N \\`a \\=a \\.a \\u{a} \\H{o}, done.\n",
            "\\end{document}\n",
        ),
    ),
    (
        // Tables: `tabular` is `\halign` with LaTeX's preamble, so this
        // checks the alignment row builder against the kernel rather than
        // amsmath.  It covers `|` rules and `\hline`, `\cline`, a `p{}`
        // column that wraps, `\multicolumn`, and a table nested in a cell.
        "tables",
        concat!(
            "\\documentclass{article}\n",
            "\\begin{document}\n",
            "\\begin{tabular}{|l|c|r|}\n",
            "\\hline\n",
            "left & centre & right \\\\\n",
            "\\hline\n",
            "a & b & c \\\\\n",
            "\\hline\n",
            "\\end{tabular}\n",
            "\\begin{tabular}{p{3cm}|c}\n",
            "\\multicolumn{2}{c}{Heading} \\\\\n",
            "\\hline\n",
            "A paragraph in a p column that wraps onto several lines of text. & x \\\\\n",
            "short & y \\\\\n",
            "\\end{tabular}\n",
            "\\begin{tabular}{c|cc}\n",
            "a & b & c \\\\\n",
            "\\cline{2-3}\n",
            "d & \\begin{tabular}{cc} 1 & 2 \\\\ 3 & 4 \\end{tabular} & f \\\\\n",
            "\\end{tabular}\n",
            "\\end{document}\n",
        ),
    ),
    (
        // Footnotes: \insert packs the note into \box\footins, the page
        // builder reserves its room, and the output routine puts the notes at
        // the bottom of the page.  A note inside a list is set at \hsize
        // rather than in the list's \parshape, and its mark is one box deep.
        "footnotes",
        concat!(
            "\\documentclass{article}\n",
            "\\begin{document}\n",
            "A sentence\\footnote{First note.} and another\\footnote{Second note, with \\emph{emphasis}.}\n",
            "\\begin{enumerate}\n",
            "\\item An item\\footnote{A note in a list.}\n",
            "\\item Another item\\footnote{Yet another.}\n",
            "\\end{enumerate}\n",
            "Text with a mark\\footnotemark[9] and its text.\\footnotetext[9]{Detached note.}\n",
            "\\end{document}\n",
        ),
    ),
    (
        // The colour package through dvips.def: every colour is a pair of
        // `color push`/`color pop` whatsits, so this is the gate on \\special
        // landing where its node sits.
        "colour",
        concat!(
            "\\documentclass{article}\n\\usepackage{color}\n\\begin{document}\n",
            "Red \\textcolor{red}{text} and {\\color{blue}blue}.\n",
            "\\end{document}\n",
        ),
    ),
    (
        // TikZ loads pgfkeys, pgfmath and the whole pgf core through a
        // document-time \usepackage.  A picture then goes out as pgf's own
        // `pgf` whatsits, which is the gate on \special contents and on the
        // arithmetic the coordinates are scanned with.
        "tikz",
        concat!(
            "\\documentclass{article}\n\\usepackage{tikz}\n\\begin{document}\n",
            "\\begin{tikzpicture}\n\\draw (0,0) -- (1,1);\n\\end{tikzpicture}\n",
            "\\end{document}\n",
        ),
    ),
    (
        // The pieces a figure is made of: a node with a frame, an arrow, a
        // thick coloured rule, a filled circle and a shifted scope.  Between
        // them they exercise \\pgfsetlinewidth, the arrow tips' marks, the
        // colour whatsits and the coordinate arithmetic of `shift`.
        "tikz-shapes",
        concat!(
            "\\documentclass{article}\n\\usepackage{tikz}\n\\begin{document}\n",
            "\\begin{tikzpicture}\n",
            "\\node[draw] at (0,0) {A};\n",
            "\\draw[->] (0,0) -- (2,0);\n",
            "\\draw[thick,blue] (0,1) rectangle (1,2);\n",
            "\\fill[red] (3,0) circle (2pt);\n",
            "\\begin{scope}[shift={(0,-2)}]\n\\draw (0,0) -- (1,1);\n\\end{scope}\n",
            "\\end{tikzpicture}\n",
            "\\end{document}\n",
        ),
    ),
    (
        // The path language: `\\foreach` (pgffor), a Bézier curve, a rotated
        // scope and an arc.  The rotation and the arc go through pgfmath's
        // sine and cosine, so this is the gate on the arithmetic as much as
        // on the path operators.
        "tikz-curves",
        concat!(
            "\\documentclass{article}\n\\usepackage{tikz}\n\\begin{document}\n",
            "\\begin{tikzpicture}\n",
            "\\foreach \\x in {0,1,2} \\draw (\\x,0) -- (\\x,1);\n",
            "\\draw (0,0) .. controls (1,1) and (2,-1) .. (3,0);\n",
            "\\begin{scope}[rotate=30]\n\\draw (0,0) rectangle (1,1);\n\\end{scope}\n",
            "\\draw (0,0) arc (0:90:1);\n",
            "\\end{tikzpicture}\n",
            "\\end{document}\n",
        ),
    ),
    (
        // A justified paragraph, which is what puts the glue set ratio under
        // the gate: the spaces have to be stretched to the line's width, and
        // the ratio's rounding decides where each space lands.  Hyphenation
        // is turned off so both engines must break at the same words --
        // pdftex's format carries patterns and this one does not.
        "justify",
        concat!(
            "\\documentclass{article}\n\\begin{document}\n",
            "\\hyphenchar\\font=-1\n",
            "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do\n",
            "eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim\n",
            "ad minim veniam, quis nostrud exercitation ullamco laboris nisi ut\n",
            "aliquip ex ea commodo consequat. Duis aute irure dolor in\n",
            "reprehenderit in voluptate velit esse cillum dolore eu fugiat nulla\n",
            "pariatur. Excepteur sint occaecat cupidatat non proident, sunt in\n",
            "culpa qui officia deserunt mollit anim id est laborum.\n",
            "\\end{document}\n",
        ),
    ),
    (
        // `\vsplit`: the split-off part takes the page's top skip and the
        // material up to the target height, the rest stays in the register.
        // This is the gate on the vertical list arithmetic -- glue between
        // boxes counts toward the height, and the split leaves the glue of
        // the break behind.
        "vsplit",
        concat!(
            "\\documentclass{article}\n\\begin{document}\n",
            "\\setbox0=\\vbox{\\hbox{A}\\vskip2pt\\hbox{B}\\vskip2pt",
            "\\hbox{C}\\vskip2pt\\hbox{D}}\n",
            "\\setbox2=\\vsplit0 to 14pt\n",
            "\\box2\n\\box0\n",
            "\\end{document}\n",
        ),
    ),
];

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

/// What `dvisvgm` draws from a DVI.  `--no-fonts` asks for paths instead of
/// font elements, so the file does not depend on where dvisvgm finds fonts.
fn svg(dir: &Path, stem: &str, dvi: &Path) -> Vec<u8> {
    let out = dir.join(format!("{stem}.svg"));
    let run = Command::new("dvisvgm")
        .args(["--no-fonts", "-o"])
        .arg(&out)
        .arg(dvi)
        .output()
        .expect("dvisvgm runs");
    assert!(run.status.success(), "dvisvgm rejects {}", dvi.display());
    std::fs::read(&out).expect("dvisvgm wrote an SVG")
}

/// Drop the font number from a glyph id: dvisvgm numbers the fonts in the
/// order the DVI defines them, which the format is free to choose
/// differently.  The comparison above already says which font each glyph
/// came from, so only the picture is left to check here.
///
/// The definitions are then sorted: they are a set, and their order is the
/// font numbering again.  Everything else keeps its order, so the sequence
/// of `use` elements -- the drawing itself -- is still compared.
fn unnumbered(svg: &[u8]) -> String {
    let text = String::from_utf8_lossy(svg);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c != 'g' {
            continue;
        }
        let mut digits = String::new();
        while chars.peek().is_some_and(char::is_ascii_digit) {
            digits.push(chars.next().expect("a digit"));
        }
        // `g<font>-<code>`: keep the hyphen, drop the number.  Anything else
        // that happens to start with a g keeps what it had.
        if digits.is_empty() || chars.peek() != Some(&'-') {
            out.push_str(&digits);
        }
    }
    let (defs, rest): (Vec<&str>, Vec<&str>) = out
        .lines()
        .partition(|line| line.starts_with("<path id='g-"));
    let mut defs = defs;
    defs.sort_unstable();
    format!("{}\n{}", rest.join("\n"), defs.join("\n"))
}

#[test]
fn a_latex_document_sets_the_same_page_as_pdflatex() {
    let Some(root) = texlive() else {
        return;
    };
    if Command::new("pdflatex").arg("--version").output().is_err() {
        return;
    }

    let format = format(&root);
    for (name, body) in DOCUMENTS {
        let dir = scratch(name);
        let dvi = port_dvi(name, body, &root, &dir, &format);

        let reference = Command::new("pdflatex")
            .current_dir(&dir)
            .args([
                "-interaction=batchmode",
                "-output-format=dvi",
                "-jobname=reference",
                &format!("{name}.tex"),
            ])
            .output()
            .expect("pdflatex runs");
        assert!(
            reference.status.success(),
            "{name}: pdflatex failed: {}",
            String::from_utf8_lossy(&reference.stdout)
        );

        let port = commands(&dvi);
        let reference = commands(&dir.join("reference.dvi"));
        assert!(!port.is_empty(), "{name}: the port wrote no page");
        assert_eq!(
            port.len(),
            reference.len(),
            "{name}: the port wrote {} commands and pdflatex {}\n\
             port: {port:#?}\nreference: {reference:#?}",
            port.len(),
            reference.len()
        );
        for (at, (got, want)) in port.iter().zip(&reference).enumerate() {
            assert_eq!(
                got, want,
                "{name}: command {at} differs\nport: {port:#?}\nreference: {reference:#?}"
            );
        }

        // The exit criterion's third half: a renderer draws the same
        // picture from the two files.  The TikZ figure is the one that
        // matters, but every document goes through it -- a special in the
        // wrong place changes the drawing without changing the commands
        // the comparison above looks at.
        if Command::new("dvisvgm").arg("--version").output().is_ok() {
            let ours = unnumbered(&svg(&dir, "port", &dvi));
            let theirs = unnumbered(&svg(&dir, "reference", &dir.join("reference.dvi")));
            assert_eq!(ours, theirs, "{name}: dvisvgm draws a different picture");
        }

        // The exit criterion's second half: a driver accepts the file.
        // dvipdfmx is the one the roadmap names.
        if Command::new("dvipdfmx").arg("--version").output().is_ok() {
            let accepted = Command::new("dvipdfmx")
                .current_dir(&dir)
                .args(["-q", "-o", "out.pdf", &format!("{name}.dvi")])
                .output()
                .expect("dvipdfmx runs");
            assert!(
                accepted.status.success(),
                "{name}: dvipdfmx rejects the DVI: {}",
                String::from_utf8_lossy(&accepted.stderr)
            );
            let pdf = std::fs::read(dir.join("out.pdf")).expect("dvipdfmx wrote a PDF");
            assert!(pdf.starts_with(b"%PDF-"), "{name}: the output is a PDF");
        }
    }
}

/// A document that reads what it wrote: `\tableofcontents`, `\label` and
/// `\ref` need the `.aux` of an earlier run, so both engines run twice and
/// the second run is the one compared -- that is the run a reader sees.
#[test]
fn a_two_pass_document_sets_the_same_page_as_pdflatex() {
    let Some(root) = texlive() else {
        return;
    };
    if Command::new("pdflatex").arg("--version").output().is_err() {
        return;
    }

    let name = "two-pass";
    let body = concat!(
        "\\documentclass{article}\n\\begin{document}\n",
        "\\tableofcontents\n",
        "\\section{One}\\label{sec:one}\nSome text.\n",
        "\\subsection{Two}\n",
        "See section~\\ref{sec:one}.\n",
        "\\end{document}\n",
    );
    let format = format(&root);
    let dir = scratch(name);
    // The first run writes the .aux and .toc the second one reads.
    let _ = port_dvi(name, body, &root, &dir, &format);
    let dvi = port_dvi(name, body, &root, &dir, &format);

    for run in 0..2 {
        let reference = Command::new("pdflatex")
            .current_dir(&dir)
            .args([
                "-interaction=batchmode",
                "-output-format=dvi",
                "-jobname=reference",
                &format!("{name}.tex"),
            ])
            .output()
            .expect("pdflatex runs");
        assert!(
            reference.status.success(),
            "{name}: pdflatex failed on run {run}: {}",
            String::from_utf8_lossy(&reference.stdout)
        );
    }

    let port = commands(&dvi);
    let reference = commands(&dir.join("reference.dvi"));
    assert!(
        port.len() > 20,
        "{name}: the port wrote {} commands; the contents page is missing",
        port.len()
    );
    assert_eq!(
        port.len(),
        reference.len(),
        "{name}: the port wrote {} commands and pdflatex {}\n\
         port: {port:#?}\nreference: {reference:#?}",
        port.len(),
        reference.len()
    );
    for (at, (got, want)) in port.iter().zip(&reference).enumerate() {
        assert_eq!(
            got, want,
            "{name}: command {at} differs\nport: {port:#?}\nreference: {reference:#?}"
        );
    }
}
