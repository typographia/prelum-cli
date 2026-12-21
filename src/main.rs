//! `prelum` — the command line.
//!
//! `prelum FILE` typesets a document and writes its SVG.  The engine is a
//! library and the binary is a thin skin over it: read the source, run the
//! interpreter, walk the pages into a scene, write the scene.  Nothing here
//! knows what a box is.
//!
//! Fonts are found by name: `NAME.tfm` for the metrics and `NAME.pfb` for the
//! shapes, in every `--font-dir`, then in `$PRELUM_FONTS`, then next to the
//! document.  There is no font map file yet and no cache: the name a TFM has
//! is the name the font program has.
//!
//! `\input` and `\openin` search `--input-dir`, then `$PRELUM_INPUTS`, then
//! the document's own directory.  The two searches are separate because a
//! TeX installation keeps them apart: metrics and shapes under `fonts/`,
//! sources and data under `tex/`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use prelum_box::Node;
use prelum_expand::eqtb::DimenPar;
use prelum_expand::{DiagnosticKind, FileSource, FontSource, Interpreter, Stop};
use prelum_font_otf::Font as OpenType;
use prelum_input::{BytesSource, Catcode, CatcodeTable, Lexer, Personality, Token};
use prelum_scene::{CodeSpace, Font, FontId, Scene};
use prelum_type1::{Library, Path as GlyphPath};

/// Exit codes, as `docs/07-spec.md` 10.1 gives them.
const OK: u8 = 0;
const TYPESET: u8 = 1;
const USAGE: u8 = 2;
const IO: u8 = 3;

/// One complaint, in the shape TeX prints it.  `\show`-style diagnostics
/// carry no name of their own; an undefined control sequence does, and TeX
/// shows it in the context line that follows the complaint -- this puts it
/// on the complaint line instead, which is what a reader of this output
/// wants.
fn print_diagnostic(kind: &DiagnosticKind) {
    match kind {
        DiagnosticKind::UndefinedControlSequence { name } => {
            eprintln!("! Undefined control sequence: \\{name}");
        }
        other => eprintln!("! {other}"),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("dvi-diff") {
        return match dvi_diff(&args[1..]) {
            Ok(true) => ExitCode::from(OK),
            Ok(false) => ExitCode::from(TYPESET),
            Err(message) => {
                eprintln!("prelum: {message}");
                ExitCode::from(USAGE)
            }
        };
    }
    if args.first().map(String::as_str) == Some("tokens") {
        let mut personality = Personality::PdfTeX;
        let mut path = None;
        let mut at = 1;
        while at < args.len() {
            match args[at].as_str() {
                "--personality" => {
                    at += 1;
                    let Some(name) = args.get(at) else {
                        usage();
                        return ExitCode::from(USAGE);
                    };
                    match Personality::from_name(name) {
                        Some(found) => personality = found,
                        None => {
                            eprintln!("prelum: --personality {name} is not pdftex, xetex or luatex");
                            return ExitCode::from(USAGE);
                        }
                    }
                }
                other => path = Some(other),
            }
            at += 1;
        }
        let Some(path) = path else {
            usage();
            return ExitCode::from(USAGE);
        };
        return match dump_tokens(path, personality) {
            Ok(()) => ExitCode::from(OK),
            Err(error) => {
                eprintln!("prelum: {path}: {error}");
                ExitCode::from(IO)
            }
        };
    }
    let options = match Options::parse(&args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            usage();
            return ExitCode::from(OK);
        }
        Err(message) => {
            eprintln!("prelum: {message}");
            usage();
            return ExitCode::from(USAGE);
        }
    };
    ExitCode::from(compile(&options))
}

/// What the command line asked for.
struct Options {
    /// The document to read.
    input: PathBuf,
    /// Where the SVG goes, if `-o` said.
    output: Option<PathBuf>,
    /// The name the output and the log take, if `--jobname` said.
    jobname: Option<String>,
    /// Where the output and the log go, if `--output-directory` said.
    directory: Option<PathBuf>,
    /// Where the fonts are looked for first.
    font_dirs: Vec<PathBuf>,
    /// Where `\input` and `\openin` look first.
    input_dirs: Vec<PathBuf>,
    /// Font map files: which program a TeX font name is drawn from.
    map_files: Vec<PathBuf>,
    /// Where the encoding files a map line names are looked for.
    encoding_dirs: Vec<PathBuf>,
    /// Draw each glyph as a path instead of embedding a font.
    outlines: bool,
    /// A dumped format to load before the document, if `--format` said or the
    /// first argument was TeX's `&format` line.
    format: Option<PathBuf>,
    /// The first input line as TeX echoes it after `**` (open_log_file,
    /// tex.web:10325-10332).  `None` when the format did not come from an
    /// `&` argument, because the `**` line is that argument's echo.
    startup: Option<String>,
    /// Run documents with a Lua interpreter: `\directlua` is defined and
    /// its chunks run.  Off by default, because the name is LuaTeX's alone
    /// and a pdfTeX run must leave it undefined.
    lua: bool,
    /// A log to replay: its `LUA READ` lines are the machine facts a run
    /// read, and priming the interpreter with them makes the run repeatable.
    lua_replay: Option<PathBuf>,
    /// Start as iniTeX does -- every parameter zero and every character
    /// "other" -- instead of in the state plain.tex leaves behind, if `-ini`
    /// said.  Building a format is the reason this exists: latex.ltx tests
    /// for it before it trusts the engine.
    ini: bool,
    /// What to write: the scene as SVG, or the page list as DVI.
    target: Target,
    /// Which engine to be: `pdftex` (the default) or `xetex`.
    personality: Personality,
}

impl Options {
    /// Parse the arguments; `Ok(None)` means help was asked for.
    fn parse(args: &[String]) -> Result<Option<Options>, String> {
        let mut options = Options {
            input: PathBuf::new(),
            output: None,
            jobname: None,
            directory: None,
            font_dirs: Vec::new(),
            input_dirs: Vec::new(),
            map_files: Vec::new(),
            encoding_dirs: Vec::new(),
            outlines: false,
            lua: false,
            lua_replay: None,
            format: None,
            startup: None,
            ini: false,
            target: Target::Svg,
            personality: Personality::PdfTeX,
        };
        let mut at = 0;
        let mut input = None;
        // The `&name` of TeX's first input line (`&etrip etrip`, tex.web:10138).
        let mut ampersand: Option<String> = None;
        while at < args.len() {
            let argument = args[at].as_str();
            match argument {
                "-h" | "--help" => return Ok(None),
                "-o" => options.output = Some(PathBuf::from(take(args, &mut at, "-o")?)),
                "--jobname" => options.jobname = Some(take(args, &mut at, "--jobname")?),
                "--output-directory" => {
                    options.directory =
                        Some(PathBuf::from(take(args, &mut at, "--output-directory")?));
                }
                "--font-dir" => {
                    options
                        .font_dirs
                        .push(PathBuf::from(take(args, &mut at, "--font-dir")?));
                }
                "--input-dir" => {
                    options
                        .input_dirs
                        .push(PathBuf::from(take(args, &mut at, "--input-dir")?));
                }
                "--map-file" => {
                    options
                        .map_files
                        .push(PathBuf::from(take(args, &mut at, "--map-file")?));
                }
                "--encoding-dir" => {
                    options.encoding_dirs.push(PathBuf::from(take(
                        args,
                        &mut at,
                        "--encoding-dir",
                    )?));
                }
                "--format" => {
                    options.format = Some(PathBuf::from(take(args, &mut at, "--format")?));
                }
                "--personality" => {
                    let name = take(args, &mut at, "--personality")?;
                    options.personality = Personality::from_name(&name)
                        .ok_or_else(|| format!("--personality {name} is not pdftex, xetex or luatex"))?;
                }
                "--outlines" => options.outlines = true,
                "--lua" => options.lua = true,
                "--lua-replay" => {
                    options.lua_replay = Some(PathBuf::from(take(args, &mut at, "--lua-replay")?));
                }
                "-ini" | "--ini" => options.ini = true,
                "-T" => {
                    let target = take(args, &mut at, "-T")?;
                    options.target = match target.as_str() {
                        "svg" => Target::Svg,
                        "dvi" => Target::Dvi,
                        "xdv" => Target::Xdv,
                        other => return Err(format!("-T {other} is not a target")),
                    };
                }
                other if other.starts_with('-') => {
                    return Err(format!("unknown option '{other}'"));
                }
                other if other.starts_with('&') => {
                    // TeX's `&format` line: a format name, then the document
                    // (either after a space or as the next argument).  The
                    // line is echoed after `**` and the log starts with it.
                    if ampersand.is_some() {
                        return Err("more than one &format".to_string());
                    }
                    let rest = &other[1..];
                    let (name, file) = match rest.split_once(char::is_whitespace) {
                        Some((name, file)) => (name, Some(file.trim())),
                        None => (rest, None),
                    };
                    if name.is_empty() {
                        return Err("& needs a format name".to_string());
                    }
                    ampersand = Some(name.to_string());
                    options.format = Some(PathBuf::from(format!("{name}.fmt")));
                    if let Some(file) = file.filter(|f| !f.is_empty()) {
                        if input.is_some() {
                            return Err("more than one input file".to_string());
                        }
                        input = Some(PathBuf::from(file));
                    }
                }
                other => {
                    if input.is_some() {
                        return Err("more than one input file".to_string());
                    }
                    input = Some(PathBuf::from(other));
                }
            }
            at += 1;
        }
        options.input = input.ok_or("no input file")?;
        if let Some(name) = ampersand {
            options.startup = Some(format!("&{name} {}", options.input.display()));
        }
        Ok(Some(options))
    }
}

/// The value of an option that needs one.
fn take(args: &[String], at: &mut usize, option: &str) -> Result<String, String> {
    *at += 1;
    args.get(*at)
        .cloned()
        .ok_or_else(|| format!("{option} needs a value"))
}

/// Typeset, write the SVG and the log, and say how it went.
fn compile(options: &Options) -> u8 {
    // A personality and a target have to agree on the DVI family.  XDV is the
    // only page-list format an OpenType font can be written in -- a native
    // font has no fnt_def and a glyph id has no set1 -- so a xetex run asked
    // for DVI is refused rather than made into a file xdvipdfmx would misread
    // (docs/08 F5, docs/12 7.2).  The reverse would write a DVI id byte for a
    // file whose glyphs are not TFM codes.
    match (options.personality, options.target) {
        (Personality::XeTeX, Target::Dvi) => {
            eprintln!("prelum: the xetex personality writes XDV, not DVI; use -T xdv");
            return USAGE;
        }
        (Personality::PdfTeX, Target::Xdv) => {
            eprintln!("prelum: the pdftex personality writes DVI, not XDV; use -T dvi");
            return USAGE;
        }
        _ => {}
    }
    let path = source_path(&options.input);
    let source = match std::fs::read(&path) {
        Ok(source) => source,
        Err(error) => {
            eprintln!("prelum: {}: {error}", path.display());
            return IO;
        }
    };

    // The document's own directory comes before the search paths, so a
    // `\input` next to the document wins over one in a shared tree.
    let mut tail = Vec::new();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            tail.push(parent.to_path_buf());
        }
    }
    tail.push(PathBuf::from("."));

    let mut dirs = options.font_dirs.clone();
    if let Some(environment) = std::env::var_os("PRELUM_FONTS") {
        dirs.extend(std::env::split_paths(&environment));
    }
    dirs.extend(tail.iter().cloned());

    let mut inputs = options.input_dirs.clone();
    if let Some(environment) = std::env::var_os("PRELUM_INPUTS") {
        inputs.extend(std::env::split_paths(&environment));
    }
    // `\openout` writes into the output directory; a later run reads what a
    // previous pass wrote there (LaTeX reads its own `.aux` and `.toc`).
    if let Some(directory) = &options.directory {
        inputs.insert(0, directory.clone());
    }
    inputs.extend(tail);

    // An `&name` line names the format the way a document names an input, so
    // the roots that hold the document hold the format too.
    let format_path = options.format.as_ref().map(|format| {
        if format.is_absolute() || format.exists() {
            format.clone()
        } else {
            inputs
                .iter()
                .map(|dir| dir.join(format))
                .find(|path| path.exists())
                .unwrap_or_else(|| format.clone())
        }
    });
    let mut interpreter = match &format_path {
        Some(format) => match load_format(format) {
            Ok(interpreter) if interpreter.personality() == options.personality => interpreter,
            // A format records the personality that wrote it, and the two
            // are not interchangeable: the primitive table differs, so a
            // pdftex image read by xetex would bind the wrong meanings
            // (docs/08 F10).
            Ok(interpreter) => {
                eprintln!(
                    "prelum: {} was written by the {} personality, not {}",
                    format.display(),
                    interpreter.personality().name(),
                    options.personality.name()
                );
                return USAGE;
            }
            Err(code) => return code,
        },
        // iniTeX fills the tables and nothing else: every parameter is zero
        // and every character is "other", which is the state latex.ltx tests
        // for before it trusts the engine (latex.ltx:98).
        None if options.ini => Interpreter::with_personality(
            options.personality,
            CatcodeTable::initex(),
        ),
        None => Interpreter::plain_with_personality(options.personality, CatcodeTable::plain()),
    };
    interpreter.set_font_source(Box::new(Files { dirs: dirs.clone() }));
    interpreter.set_file_source(Box::new(Files {
        dirs: inputs.clone(),
    }));
    // `\directlua` is LuaTeX's, and a pdfTeX run leaves it undefined --
    // `latex.ltx` tells the engines apart by that test.  `--lua` defines it
    if options.lua {
        #[cfg(feature = "lua")]
        interpreter.set_lua_source(Box::new(LuaHook {
        lua: prelum_lua::Lua::with_roots(&inputs),
        replay: options
            .lua_replay
            .as_deref()
            .map(replay_reads)
            .unwrap_or_default(),
    }));
        #[cfg(not(feature = "lua"))]
        {
            eprintln!("prelum: --lua needs a build with the `lua` feature");
            return IO;
        }
    }
    interpreter.set_jobname(&job_name(options, &path));
    // `\openout` writes where the output goes, so a document that writes its
    // own `.aux` does not scatter files next to the sources.
    let out_dir = options
        .directory
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    interpreter.set_file_sink(Box::new(Output { dir: out_dir }));
    interpreter.push_source(Box::new(BytesSource::file(
        path.to_string_lossy().into_owned(),
        source,
    )));
    let stop = interpreter.run();

    // `\dump` ends the run so that the host can write the tables
    // (tex.web:20471); there is no page to draw.
    if stop == Stop::Dumped {
        return write_format(options, &path, &interpreter);
    }

    if options.target != Target::Svg {
        return write_dvi(options, &path, &interpreter, stop);
    }

    let scene = scene_of(&interpreter, &inputs);
    let map = font_map(&options.map_files);

    let mut svg = String::new();
    if options.outlines {
        let Some(fonts) = Fonts::load(&scene, &dirs, &map, &options.encoding_dirs) else {
            return IO;
        };
        if let Err(error) = prelum_svg::write_outlines(&scene, &fonts, &mut svg) {
            eprintln!("prelum: {error}");
            return TYPESET;
        }
    } else {
        let Some(library) = library(&scene, &dirs, &map, &options.encoding_dirs) else {
            return IO;
        };
        let warnings = match prelum_svg::write_embedded(&scene, &library, &mut svg) {
            Ok(warnings) => warnings,
            Err(error) => {
                eprintln!("prelum: {error}");
                return TYPESET;
            }
        };
        for warning in &warnings {
            match warning {
                prelum_svg::Warning::RestrictedFont { font } => eprintln!(
                    "prelum: {} is marked restricted; its text is drawn as outlines",
                    String::from_utf8_lossy(font)
                ),
            }
        }
    }

    let output = output_path(options, &path, "svg");
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                eprintln!("prelum: {}: {error}", parent.display());
                return IO;
            }
        }
    }
    if let Err(error) = std::fs::write(&output, &svg) {
        eprintln!("prelum: {}: {error}", output.display());
        return IO;
    }
    let _ = std::fs::write(
        output.with_extension("log"),
        log_with(
            &startup_text(options),
            interpreter.transcript(),
            scene.direction_problems(),
        ),
    );

    let mut failed = !interpreter.diagnostics().is_empty();
    for diagnostic in interpreter.diagnostics() {
        print_diagnostic(&diagnostic.kind);
    }
    if let Stop::Unsupported(name) = stop {
        failed = true;
        eprintln!(
            "! \\{} is not implemented yet",
            String::from_utf8_lossy(interpreter.interner().name(name))
        );
    }
    if failed {
        TYPESET
    } else {
        OK
    }
}

/// What the file is written as.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    /// The scene, as SVG.
    Svg,
    /// The page list, as DVI (docs/01-architecture.md).
    Dvi,
    /// The page list, as XDV: the xetex personality's DVI-family format.
    Xdv,
}

/// The font table the DVI writer needs: name, checksum and sizes.
struct DviFonts<'a> {
    eqtb: &'a prelum_expand::Eqtb,
}

impl prelum_dvi::FontTable for DviFonts<'_> {
    fn def(&self, font: u16) -> Option<prelum_dvi::FontDef> {
        let f = self.eqtb.font(font);
        let tfm = f.metrics.as_ref()?;
        Some(prelum_dvi::FontDef {
            name: f.base_name.to_vec(),
            area: Vec::new(),
            checksum: tfm.checksum(),
            scale: f.size,
            design: tfm.design_size(),
            letterspace_shift: f.letterspace.map_or(0, |ls| ls.shift),
            letterspace_delta: f.letterspace.map_or(0, |ls| ls.delta),
        })
    }
}

/// \shipout to DVI or XDV: the page list, not the scene.
fn write_dvi(options: &Options, input: &Path, interpreter: &Interpreter, stop: Stop) -> u8 {
    let (format, extension) = match options.target {
        Target::Xdv => (prelum_dvi::DviFormat::Xdv, "xdv"),
        _ => (prelum_dvi::DviFormat::Dvi, "dvi"),
    };
    let eqtb = interpreter.expander().eqtb();
    // Every shipped page, hbox or vbox: `ship_out` takes either
    // (tex.web:12738), so filtering to vboxes would drop `\shipout\hbox{x}`.
    let pages = interpreter.pages();
    // The counters each page recorded at shipout, not the ones left at the end
    // of the run (tex.web:12650).
    let counts = interpreter.page_counts();
    let comment = format!("prelum {}", env!("CARGO_PKG_VERSION"));
    let fonts = DviFonts { eqtb };
    let (bytes, problems) =
        prelum_dvi::write_as_with_problems(format, pages, &fonts, comment.as_bytes(), counts);

    let output = output_path(options, input, extension);
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                eprintln!("prelum: {}: {error}", parent.display());
                return IO;
            }
        }
    }
    if let Err(error) = std::fs::write(&output, bytes) {
        eprintln!("prelum: {}: {error}", output.display());
        return IO;
    }
    let _ = std::fs::write(
        output.with_extension("log"),
        log_with(&startup_text(options), interpreter.transcript(), problems),
    );

    let mut failed = !interpreter.diagnostics().is_empty();
    for diagnostic in interpreter.diagnostics() {
        print_diagnostic(&diagnostic.kind);
    }
    if let Stop::Unsupported(name) = stop {
        failed = true;
        eprintln!(
            "! \\{} is not implemented yet",
            String::from_utf8_lossy(interpreter.interner().name(name))
        );
    }
    if failed {
        TYPESET
    } else {
        OK
    }
}

/// The opening of the transcript when the run was started by TeX's `&format`
/// line: the banner, then the mode line, then the line echoed after `**`
/// (open_log_file, tex.web:10325-10332).  A `--format` run has no `**` line
/// because there was no first input line to echo.
fn startup_text(options: &Options) -> String {
    let Some(line) = &options.startup else {
        return String::new();
    };
    format!(
        "This is Prelum, Version {} ({})\nentering extended mode\n**{line}\n",
        env!("CARGO_PKG_VERSION"),
        options.personality.name()
    )
}

/// The engine's log with the writer's `\endL or \endR problem` report appended
/// when a list ended with an unmatched direction directive (etex.ch:3979).
fn log_with(
    startup: &str,
    transcript: &str,
    problems: prelum_box::direction::LrProblems,
) -> String {
    let mut log = String::with_capacity(startup.len() + transcript.len());
    log.push_str(startup);
    log.push_str(transcript);
    if let Some(line) = problems.report() {
        if !log.is_empty() && !log.ends_with('\n') {
            log.push('\n');
        }
        log.push_str(&line);
        log.push('\n');
    }
    log
}

/// Load a dumped format, or say why it cannot be read.
fn load_format(path: &Path) -> Result<Interpreter, u8> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("prelum: {}: {error}", path.display());
            return Err(IO);
        }
    };
    prelum_format::load(&bytes).map_err(|error| {
        eprintln!("prelum: {}: {error}", path.display());
        TYPESET
    })
}

/// `\dump`: write the tables the run built, as `JOBNAME.fmt`.
fn write_format(options: &Options, input: &Path, interpreter: &Interpreter) -> u8 {
    let output = output_path(options, input, "fmt");
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                eprintln!("prelum: {}: {error}", parent.display());
                return IO;
            }
        }
    }
    if let Err(error) = std::fs::write(&output, prelum_format::save(interpreter)) {
        eprintln!("prelum: {}: {error}", output.display());
        return IO;
    }
    let _ = std::fs::write(
        output.with_extension("log"),
        format!("{}{}", startup_text(options), interpreter.transcript()),
    );
    for diagnostic in interpreter.diagnostics() {
        print_diagnostic(&diagnostic.kind);
    }
    if interpreter.diagnostics().is_empty() {
        OK
    } else {
        TYPESET
    }
}

/// The document, with `.tex` added when the name has no extension and no file.
fn source_path(input: &Path) -> PathBuf {
    if input.extension().is_none() && !input.exists() {
        input.with_extension("tex")
    } else {
        input.to_path_buf()
    }
}

/// The name of the run: `--jobname`, or the input file's stem.  It names the
/// output, the log, and what `\jobname` reports.
fn job_name(options: &Options, input: &Path) -> String {
    match &options.jobname {
        Some(name) => name.clone(),
        None => input
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "prelum".to_string()),
    }
}

/// Where the output goes: `-o` as given, or the job name in the output
/// directory with `extension`.
fn output_path(options: &Options, input: &Path, extension: &str) -> PathBuf {
    if let Some(output) = &options.output {
        return output.clone();
    }
    let name = format!("{}.{extension}", job_name(options, input));
    match &options.directory {
        Some(directory) => directory.join(name),
        None => PathBuf::from(name),
    }
}

/// The engine's font table as the scene wants it, and the pages as a scene.
/// The driver's PostScript prologue, in the order dvips reads it.
///
/// A `ps:` program is written against these definitions: `a` is `moveto`,
/// `pgfe` is the rectangle helper, `@beginspecial` sets a picture up.  They
/// come from the dvips tree, not from this repository, and a document that
/// has no picture does not need them.
const PROLOGUE: [&str; 4] = ["tex.pro", "texps.pro", "special.pro", "color.pro"];

/// The text of `name` in the first input directory that has it.
fn prologue_text(dirs: &[PathBuf], name: &str) -> Option<String> {
    dirs.iter()
        .find_map(|dir| std::fs::read_to_string(dir.join(name)).ok())
}

fn scene_of(interpreter: &Interpreter, inputs: &[PathBuf]) -> Scene {
    let eqtb = interpreter.expander().eqtb();
    // Each font's glyph code means what its metrics say: a TFM's code is a
    // slot in an encoding, an OpenType font's is a glyph id (docs/12 7.1).
    let mut fonts = Vec::with_capacity(eqtb.font_count());
    let mut spaces = Vec::with_capacity(eqtb.font_count());
    for index in 0..eqtb.font_count() {
        let font = eqtb.font(u16::try_from(index).unwrap_or(0));
        spaces.push(
            match font.metrics.as_ref().and_then(|metrics| metrics.open_type()) {
                Some(_) => CodeSpace::GlyphId,
                None => CodeSpace::Tex,
            },
        );
        fonts.push(Font {
            name: font.base_name.clone(),
            size: font.size,
            shift: font.letterspace.map_or(0, |ls| ls.shift),
        });
    }
    // The DVI page's origin is one inch in from the paper's corner, shifted
    // by `\hoffset` and `\voffset`; the sheet's size comes from the
    // document's `papersize` special or, failing that, from the page box.
    let paper = prelum_scene::Paper {
        width: eqtb.dimen_par(DimenPar::PdfPageWidth),
        height: eqtb.dimen_par(DimenPar::PdfPageHeight),
        x: 4_736_286i32.saturating_add(eqtb.dimen_par(DimenPar::HOffset)),
        y: 4_736_286i32.saturating_add(eqtb.dimen_par(DimenPar::VOffset)),
    };
    let mut scene = Scene::default();
    // A `psfile=` is a file name, and dvips resolves one against its search
    // path; the engine's is the same list `\input` uses.
    for dir in inputs {
        scene.add_input_dir(dir);
    }
    for name in PROLOGUE {
        if let Some(text) = prologue_text(inputs, name) {
            scene.prologue(&text);
        }
    }
    for page in interpreter.pages() {
        if let Node::VList(list) = page {
            scene.push_page_on_coded(list, &fonts, &spaces, paper);
        }
    }
    scene
}

/// The entries of every `--map-file`, in the order they were given.
fn font_map(files: &[PathBuf]) -> prelum_font_tfm::Map {
    let mut map = prelum_font_tfm::Map::new();
    for file in files {
        match std::fs::read_to_string(file) {
            Ok(text) => map.parse(&text),
            Err(error) => eprintln!("prelum: {}: {error}", file.display()),
        }
    }
    map
}

/// One font the scene draws with: its TeX name, the program file the map
/// names, and the encoding the map names, if it names one.
struct Resolved {
    name: Box<[u8]>,
    file: String,
    encoding: Option<Vec<Option<Box<[u8]>>>>,
    /// A virtual font: the program lives in its base fonts, and `file` is
    /// empty.
    virtual_font: Option<prelum_font_tfm::vf::VirtualFont>,
    /// How the scene's glyph codes are read for this font.
    space: CodeSpace,
}

/// The programs the scene's fonts need, in the order the scene first uses
/// them.
///
/// A map entry decides the file name and the encoding when there is one; a
/// font the map does not know is looked for as `NAME.pfb`, which is what a
/// document with no map file gets.
fn resolve(
    scene: &Scene,
    map: &prelum_font_tfm::Map,
    encoding_dirs: &[PathBuf],
    dirs: &[PathBuf],
) -> Option<Vec<Resolved>> {
    let mut resolved: Vec<Resolved> = Vec::new();
    for (index, font) in scene.fonts().iter().enumerate() {
        if resolved.iter().any(|known| known.name == font.name) {
            continue;
        }
        let id = FontId(u16::try_from(index).unwrap_or(0));
        let space = scene.code_space(id);
        // A font loaded from a file name (a native OpenType font) is its own
        // program: there is no map entry and no `NAME.pfb`.
        if let Ok(text) = std::str::from_utf8(&font.name) {
            // The name as written, or with the extension the engine tried
            // when it had to guess: LaTeX asks for `[lmroman10-regular]` and
            // the file is `lmroman10-regular.otf`, so the resolved program
            // is whichever of those the directories hold.
            if let Some(file) = open_type_file(dirs, text) {
                resolved.push(Resolved {
                    name: font.name.clone(),
                    file,
                    encoding: None,
                    virtual_font: None,
                    space,
                });
                continue;
            }
        }
        // A virtual font has no program of its own: its `.vf` says which
        // real font each character comes from, and those are what get
        // loaded.  `ptmb8t` is one -- T1 Times bold -- and asking for
        // `ptmb8t.pfb` is asking for a file that never exists.
        if let Some(bytes) = read(dirs, &font.name, "vf") {
            if let Some(vf) = prelum_font_tfm::vf::VirtualFont::parse(&bytes) {
                resolved.push(Resolved {
                    name: font.name.clone(),
                    file: String::new(),
                    encoding: None,
                    virtual_font: Some(vf.clone()),
                    space,
                });
                // A base font is an ordinary font: the map names its
                // program and its encoding, and the encoding is what makes
                // its codes mean the characters the `.vf` picked.
                for base in &vf.fonts {
                    if base.is_empty()
                        || resolved
                            .iter()
                            .any(|known| known.name.as_ref() == base.as_slice())
                    {
                        continue;
                    }
                    resolved.push(entry(base, map, encoding_dirs, dirs, CodeSpace::Tex));
                }
                continue;
            }
        }
        resolved.push(entry(&font.name, map, encoding_dirs, dirs, space));
    }
    Some(resolved)
}

/// One font, as the map names it: the program file and the encoding.
fn entry(
    name: &[u8],
    map: &prelum_font_tfm::Map,
    encoding_dirs: &[PathBuf],
    dirs: &[PathBuf],
    space: CodeSpace,
) -> Resolved {
    let found = map.get(name);
    let file = match found {
        Some(found) => found.file.clone(),
        None => format!("{}.pfb", String::from_utf8_lossy(name)),
    };
    let encoding = found
        .and_then(|found| found.encoding.as_deref())
        .map(|name| {
            let data = read_named(encoding_dirs, name).or_else(|| read_named(dirs, name));
            match data {
                Some(data) => prelum_font_tfm::Encoding::parse(&data),
                None => {
                    eprintln!("prelum: cannot find {name}");
                    prelum_font_tfm::Encoding::parse(b"")
                }
            }
        })
        .map(|encoding| encoding.names().to_vec());
    Resolved {
        name: name.to_vec().into_boxed_slice(),
        file,
        encoding,
        virtual_font: None,
        space,
    }
}

/// The OpenType program a scene font names, or `None` when there is none.
///
/// A name with an extension is the file itself.  A name without one --
/// LaTeX's TU branch asks for `[lmroman10-regular]` -- is tried with the
/// three OpenType extensions, the same guess the engine makes when it reads
/// the font, so that the writer resolves the file the engine loaded.
fn open_type_file(dirs: &[PathBuf], name: &str) -> Option<String> {
    if is_opentype(name) {
        return read_named(dirs, name).map(|_| name.to_string());
    }
    for extension in [".otf", ".ttf", ".ttc"] {
        let file = format!("{name}{extension}");
        if read_named(dirs, &file).is_some() {
            return Some(file);
        }
    }
    None
}

/// Whether a program file is an OpenType font rather than a Type1 one.
fn is_opentype(file: &str) -> bool {
    let lower = file.to_ascii_lowercase();
    [".otf", ".ttf", ".ttc"]
        .iter()
        .any(|extension| lower.ends_with(extension))
}

/// The Type1 programs the scene's fonts need, or `None` when one is missing.
fn library(
    scene: &Scene,
    dirs: &[PathBuf],
    map: &prelum_font_tfm::Map,
    encoding_dirs: &[PathBuf],
) -> Option<Library> {
    let mut library = Library::new();
    for resolved in resolve(scene, map, encoding_dirs, dirs)? {
        if resolved.virtual_font.is_some() {
            // Embedding a virtual font means embedding its base font and
            // rewriting the codes, which this mode does not do yet.  Say so
            // rather than writing text in a face that is not there.
            eprintln!(
                "prelum: {} is a virtual font; the embedded mode cannot set it, use --outlines",
                String::from_utf8_lossy(&resolved.name)
            );
            return None;
        }
        let Some(program) = read_named(dirs, &resolved.file) else {
            eprintln!("prelum: cannot find {}", resolved.file);
            return None;
        };
        let inserted = match &resolved.encoding {
            Some(encoding) => library.insert_with_encoding(&resolved.name, &program, encoding),
            None => library.insert(&resolved.name, &program),
        };
        if let Err(error) = inserted {
            eprintln!("prelum: {}: {error}", resolved.file);
            return None;
        }
    }
    Some(library)
}

/// The programs the scene's fonts need, each read as the format its file
/// names: a Type1 program or an OpenType font.
struct Fonts {
    fonts: Vec<FontEntry>,
}

/// One program: the TeX name it is known by, and what it parsed to.
struct FontEntry {
    name: Box<[u8]>,
    program: Program,
    encoding: Option<Vec<Option<Box<[u8]>>>>,
    /// Whether a glyph's code is a TFM code or an OpenType glyph id, which
    /// is what `--outlines` needs when there is no encoding to map it.
    space: CodeSpace,
}

/// The two outline formats the driver can read.
enum Program {
    /// A virtual font: the glyphs are in its base fonts.
    Virtual(prelum_font_tfm::vf::VirtualFont),
    /// A Type1 charstring program.
    Type1(prelum_type1::Type1),
    /// An OpenType font, whose shape is `glyf` or `CFF `.
    OpenType(OpenType),
}

impl Fonts {
    /// Read every program the scene needs.
    ///
    /// # Errors
    ///
    /// A missing file or a program neither reader understands is reported and
    /// ends the load with `None`.
    fn load(
        scene: &Scene,
        dirs: &[PathBuf],
        map: &prelum_font_tfm::Map,
        encoding_dirs: &[PathBuf],
    ) -> Option<Fonts> {
        let mut fonts = Fonts { fonts: Vec::new() };
        for resolved in resolve(scene, map, encoding_dirs, dirs)? {
            if let Some(vf) = &resolved.virtual_font {
                fonts.fonts.push(FontEntry {
                    name: resolved.name,
                    program: Program::Virtual(vf.clone()),
                    encoding: None,
                    space: resolved.space,
                });
                continue;
            }
            let Some(program) = read_named(dirs, &resolved.file) else {
                eprintln!("prelum: cannot find {}", resolved.file);
                return None;
            };
            let program = if is_opentype(&resolved.file) {
                match OpenType::parse(&program) {
                    Ok(font) => Program::OpenType(font),
                    Err(error) => {
                        eprintln!("prelum: {}: {error}", resolved.file);
                        return None;
                    }
                }
            } else {
                match prelum_type1::Type1::parse(&program) {
                    Ok(mut font) => {
                        if let Some(encoding) = &resolved.encoding {
                            font.set_encoding(encoding);
                        }
                        Program::Type1(font)
                    }
                    Err(error) => {
                        eprintln!("prelum: {}: {error}", resolved.file);
                        return None;
                    }
                }
            };
            fonts.fonts.push(FontEntry {
                name: resolved.name,
                program,
                encoding: resolved.encoding,
                space: resolved.space,
            });
        }
        Some(fonts)
    }
}

impl prelum_svg::Glyphs for Fonts {
    fn outline(&self, font: &Font, code: u32) -> Option<GlyphPath> {
        let entry = self
            .fonts
            .iter()
            .find(|entry| entry.name.as_ref() == font.name.as_ref())?;
        // A virtual font hands the work to the font its `.vf` names, at the
        // code that font uses for the same character.
        if let Program::Virtual(vf) = &entry.program {
            let (base, base_code) = vf.glyph(code)?;
            let base = self
                .fonts
                .iter()
                .find(|entry| entry.name.as_ref() == base)?;
            return outline_of(base, font.size, base_code);
        }
        outline_of(entry, font.size, code)
    }
}

/// A glyph from one program, at the font's size.
fn outline_of(entry: &FontEntry, size: i32, code: u32) -> Option<GlyphPath> {
    {
        match &entry.program {
            Program::Virtual(_) => None,
            Program::Type1(type1) => type1.outline(code, size).ok().flatten(),
            Program::OpenType(otf) => {
                let glyph = match &entry.encoding {
                    Some(names) => otf.glyph_id(names.get(code as usize)?.as_deref()?),
                    // A native page's code is already the glyph id; there is
                    // no cmap step and no encoding file to consult.
                    None if entry.space == CodeSpace::GlyphId => u16::try_from(code).ok(),
                    None => otf.glyph_id_for_char(char::from_u32(code)?),
                }?;
                otf.outline(glyph, size).ok().flatten()
            }
        }
    }
}

/// `NAME.ext` in the first directory that has it.
fn read(dirs: &[PathBuf], name: &[u8], extension: &str) -> Option<Vec<u8>> {
    let name = std::str::from_utf8(name).ok()?;
    read_named(dirs, &format!("{name}.{extension}"))
}

/// A file name, as a map or an encoding file writes it, in the first
/// directory that has it.
fn read_named(dirs: &[PathBuf], file: &str) -> Option<Vec<u8>> {
    for dir in dirs {
        if let Ok(data) = std::fs::read(dir.join(file)) {
            return Some(data);
        }
    }
    None
}

/// Where `\openout` writes: the output directory.
struct Output {
    dir: PathBuf,
}

impl prelum_expand::FileSink for Output {
    fn write(&mut self, name: &str, text: &str) -> bool {
        if !self.dir.as_os_str().is_empty() && std::fs::create_dir_all(&self.dir).is_err() {
            return false;
        }
        std::fs::write(self.dir.join(name), text).is_ok()
    }
}

/// The metric files, by name.
struct Files {
    dirs: Vec<PathBuf>,
}

impl FontSource for Files {
    fn read(&mut self, name: &[u8]) -> Option<Vec<u8>> {
        // A native font is asked for by file name: `\font\x="[file.otf]"`
        // reaches the host without the brackets (xetex.web:28340), and the
        // extension says it is not a TFM.  A TFM has no extension of its own,
        // so the two lookups do not overlap.
        let text = std::str::from_utf8(name).ok()?;
        if Path::new(text).extension().is_some() {
            return read_named(&self.dirs, text);
        }
        read(&self.dirs, name, "tfm")
    }
}

impl FileSource for Files {
    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        // TeX appends `.tex` when the name has no extension of its own.
        let file = if Path::new(name).extension().is_some() {
            name.to_string()
        } else {
            format!("{name}.tex")
        };
        self.dirs
            .iter()
            .find_map(|dir| std::fs::read(dir.join(&file)).ok())
    }

    fn modified(&mut self, name: &str) -> Option<std::time::SystemTime> {
        let file = if Path::new(name).extension().is_some() {
            name.to_string()
        } else {
            format!("{name}.tex")
        };
        self.dirs.iter().find_map(|dir| {
            std::fs::metadata(dir.join(&file))
                .ok()?
                .modified()
                .ok()
        })
    }
}

/// `\directlua`'s interpreter, when the build has one.
#[cfg(feature = "lua")]
struct LuaHook {
    lua: prelum_lua::Lua,
    /// The machine facts a recorded run read, in the order it read them.
    replay: Vec<(String, Option<String>)>,
}

/// The `LUA READ` lines of a recorded run, as the reads they record.
///
/// The line is `LUA READ <name>=<value>`, or `LUA READ <name>` for a fact
/// whose value was absent.  The first `=` separates the two, so a name may
/// contain `:` (`os.getenv:HOME`) and a value may be anything after it.
fn replay_reads(path: &std::path::Path) -> Vec<(String, Option<String>)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| line.strip_prefix("LUA READ "))
        .map(|rest| match rest.split_once('=') {
            Some((name, value)) => (name.to_string(), Some(value.to_string())),
            None => (rest.to_string(), None),
        })
        .collect()
}

#[cfg(feature = "lua")]
impl prelum_expand::LuaSource for LuaHook {
    fn prime(&mut self, input: &prelum_expand::LuaInput) {
        // A replay is the host's business: the engine says what it knows (the
        // token registers), and the host adds the recorded machine facts.
        let mut reads = input.reads.clone();
        reads.extend(self.replay.iter().cloned());
        self.lua.prime(&prelum_lua::Input {
            toks: input.toks.clone(),
            reads,
        });
    }

    fn run(&mut self, code: &[u8]) -> Result<prelum_expand::LuaOutput, String> {
        // A chunk is source text, and Lua's own scanner is UTF-8; the bytes
        // the document wrote are not, in general.
        let code = std::str::from_utf8(code)
            .map_err(|_| "the chunk is not valid UTF-8".to_string())?;
        let output = self.lua.run(code).map_err(|error| error.to_string())?;
        Ok(prelum_expand::LuaOutput {
            chunks: output
                .chunks
                .into_iter()
                .map(|chunk| prelum_expand::LuaChunk {
                    text: chunk.text,
                    other: chunk.other,
                    destination: match chunk.destination {
                        prelum_lua::ChunkDestination::Input => {
                            prelum_expand::ChunkDestination::Input
                        }
                        prelum_lua::ChunkDestination::Transcript => {
                            prelum_expand::ChunkDestination::Transcript
                        }
                    },
                })
                .collect(),
            primitives: output.primitives,
            toks: output.toks,
            reads: output.reads,
            boxes: output
                .boxes
                .into_iter()
                .map(|moved| match moved {
                    prelum_lua::BoxMove::Read { register, handle } => {
                        prelum_expand::BoxMove::Read { register, handle }
                    }
                    prelum_lua::BoxMove::Copy { from, to } => {
                        prelum_expand::BoxMove::Copy { from, to }
                    }
                    prelum_lua::BoxMove::Write { register, handle } => {
                        prelum_expand::BoxMove::Write { register, handle }
                    }
                    prelum_lua::BoxMove::Clear { register } => {
                        prelum_expand::BoxMove::Clear { register }
                    }
                })
                .collect(),
        })
    }
}

fn usage() {
    eprintln!(
        "prelum 0.0.1 — a pure-Rust TeX engine\n\
         \n\
         USAGE:\n\
         \x20   prelum [options] FILE\n\
         \n\
         OPTIONS:\n\
         \x20   -o FILE                 output path (default: JOBNAME.EXT)\n\
         \x20   -T svg|dvi|xdv          what to write: the scene, or the page list\n\
         \x20                           (dvi under pdftex, xdv under xetex)\n\
         \x20   --personality pdftex|xetex|luatex  which engine to be (default pdftex)\n\
         \x20   --jobname NAME          the name of the output and the log\n\
         \x20   --output-directory DIR  where they go\n\
         \x20   --font-dir DIR          where NAME.tfm and NAME.pfb live\n\
         \x20   --input-dir DIR         where \\input and \\openin look first\n\
         \x20   --map-file FILE         which program a font name is drawn from\n\
         \x20   --encoding-dir DIR      where a map line's .enc files live\n\
         \x20   --outlines              draw each glyph as a path, embed no font\n\
         \x20   --format FILE           load a dumped format first\n\
         \x20   --lua-replay LOG        replay the machine facts a LOG recorded\n\
         \x20   -ini                    start as iniTeX, to build a format\n\
         \x20   -h, --help              this message\n\
         \n\
         \x20   prelum tokens [--personality pdftex|xetex|luatex] FILE\n\
         \x20                           print the token stream of FILE\n\
         \x20   prelum dvi-diff A B      where two DVI files first disagree"
    );
}
/// `prelum dvi-diff A.dvi B.dvi`: where two files first disagree.
///
/// `Ok(true)` when they set the same items in the same places.  The exit
/// code is the point: a script can run this as a gate.
fn dvi_diff(args: &[String]) -> Result<bool, String> {
    let mut paths = Vec::new();
    let mut dirs = Vec::new();
    let mut at = 0;
    while at < args.len() {
        match args[at].as_str() {
            "--font-dir" => {
                at += 1;
                let value = args.get(at).ok_or("--font-dir needs a value")?;
                dirs.push(PathBuf::from(value));
            }
            other if other.starts_with('-') => return Err(format!("unknown option '{other}'")),
            other => paths.push(PathBuf::from(other)),
        }
        at += 1;
    }
    if paths.len() != 2 {
        return Err("dvi-diff needs two files".to_string());
    }
    if let Some(environment) = std::env::var_os("PRELUM_FONTS") {
        dirs.extend(std::env::split_paths(&environment));
    }
    dirs.push(PathBuf::from("."));

    let metrics = TfmMetrics {
        dirs: &dirs,
        tfms: RefCell::new(HashMap::new()),
    };
    let ours = read_dvi(&paths[0], &metrics)?;
    let theirs = read_dvi(&paths[1], &metrics)?;
    match prelum_dvi::first_divergence(&ours, &theirs) {
        None => {
            println!(
                "{} and {} set the same items",
                paths[0].display(),
                paths[1].display()
            );
            Ok(true)
        }
        Some(divergence) => {
            println!(
                "{}: page {}, item {}",
                paths[0].display(),
                divergence.page + 1,
                divergence.item
            );
            println!("  first:  {}", describe(divergence.ours));
            println!("  second: {}", describe(divergence.theirs));
            Ok(false)
        }
    }
}

fn read_dvi(
    path: &Path,
    metrics: &dyn prelum_dvi::Metrics,
) -> Result<prelum_dvi::Document, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    prelum_dvi::read(&bytes, metrics).map_err(|error| format!("{}: {error}", path.display()))
}

/// One item, for the line `dvi-diff` prints.
fn describe(item: Option<prelum_dvi::Item>) -> String {
    match item {
        None => "nothing".to_string(),
        Some(prelum_dvi::Item::Glyph { font, ch, h, v }) => {
            let shown = if (32..127).contains(&ch) {
                format!("{:?}", u8::try_from(ch).unwrap_or(b'?') as char)
            } else {
                format!("code {ch}")
            };
            format!("character {shown} of font {font} at ({h}, {v})")
        }
        Some(prelum_dvi::Item::Rule {
            h,
            v,
            width,
            height,
        }) => format!("a rule {width} wide and {height} high at ({h}, {v})"),
    }
}

/// The metrics a DVI reader needs: the TFM of each font, at the size the file
/// used it at.
struct TfmMetrics<'a> {
    dirs: &'a [PathBuf],
    tfms: RefCell<HashMap<Vec<u8>, Option<prelum_font_tfm::Tfm>>>,
}

impl prelum_dvi::Metrics for TfmMetrics<'_> {
    fn width(&self, name: &[u8], size: i32, ch: u32) -> Option<i32> {
        let mut tfms = self.tfms.borrow_mut();
        let tfm = tfms.entry(name.to_vec()).or_insert_with(|| {
            let bytes = read(self.dirs, name, "tfm")?;
            prelum_font_tfm::Tfm::parse(&bytes).ok()
        });
        let code = u16::try_from(ch).ok()?;
        tfm.as_ref()?
            .at(size)
            .char_info(code)
            .map(|info| info.width)
    }
}

fn dump_tokens(path: &str, personality: Personality) -> std::io::Result<()> {
    let source = BytesSource::from_path(path)?;
    let mut lexer = Lexer::with_personality(personality, CatcodeTable::plain());
    lexer.push(Box::new(source));

    let out = std::io::stdout();
    let mut out = out.lock();

    while let Some(token) = lexer.next_token() {
        let span = lexer.span();
        let text = match token {
            Token::Char(c, cat) => format!("char {:?} ({})", c, cat_name(cat)),
            Token::Cs(cs) => format!(
                "cs   \\{}",
                String::from_utf8_lossy(lexer.interner().name(cs))
            ),
            Token::Param(n) => format!("param #{n}"),
            Token::DontExpand => String::from("marker \\notexpanded:"),
        };
        writeln!(out, "@{:<7} {}", span.start, text)?;
    }
    Ok(())
}

fn cat_name(c: Catcode) -> &'static str {
    match c {
        Catcode::Escape => "escape",
        Catcode::BeginGroup => "begin_group",
        Catcode::EndGroup => "end_group",
        Catcode::MathShift => "math_shift",
        Catcode::AlignTab => "align_tab",
        Catcode::EndLine => "end_line",
        Catcode::Parameter => "parameter",
        Catcode::Superscript => "superscript",
        Catcode::Subscript => "subscript",
        Catcode::Ignored => "ignored",
        Catcode::Space => "space",
        Catcode::Letter => "letter",
        Catcode::Other => "other",
        Catcode::Active => "active",
        Catcode::Comment => "comment",
        Catcode::Invalid => "invalid",
    }
}
