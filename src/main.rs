//! `prelum` — the command line.
//!
//! `prelum FILE` typesets a document and writes its SVG.  The engine is a
//! library and the binary is a thin skin over it: read the source, run the
//! interpreter, walk the pages into a scene, write the scene.  Nothing here
//! knows what a box is.
//!
//! Fonts are found by name: `NAME.tfm` for the metrics and `NAME.pfb` for the
//! shapes, in every `--font-dir`, then in `$PRELUM_FONTS`, then next to the
//! document.  There is no font map file yet and no font cache: the name a TFM
//! has is the name the font program has.  Fixed-point report artifacts can be
//! persisted through `--store-dir` (see `store`).
//!
//! `\input` and `\openin` search `--input-dir`, then `$PRELUM_INPUTS`, then
//! the document's own directory.  The two searches are separate because a
//! TeX installation keeps them apart: metrics and shapes under `fonts/`,
//! sources and data under `tex/`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use prelum_box::Node;
use prelum_expand::eqtb::{DimenPar, IntPar};
use prelum_expand::{DiagnosticKind, FileSource, FontSource, Interaction, Interpreter, Stop};
use prelum_font_otf::Font as OpenType;
use prelum_input::{
    run_to_fixed_point_memo, BytesSource, Catcode, CatcodeTable, Digest, DocumentMemo,
    DocumentState, KeyBuilder, Lexer, Personality, RoundStop, Sha256, Token,
};
use prelum_scene::{CodeSpace, Font, FontId, Scene};
use prelum_type1::Path as GlyphPath;

#[allow(dead_code)]
mod store;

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
        // TeX's `char_warning` prints between `begin_diagnostic` and
        // `end_diagnostic(false)`: a warning, not an error with `!`.
        DiagnosticKind::MissingCharacter { .. } => eprintln!("{kind}"),
        other => eprintln!("! {other}"),
    }
}

fn has_error_diagnostic(interpreter: &Interpreter) -> bool {
    interpreter
        .diagnostics()
        .iter()
        .any(|diagnostic| !matches!(diagnostic.kind, DiagnosticKind::MissingCharacter { .. }))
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
    /// The interaction mode from `-interaction=<mode>`, as web2c's engines
    /// take it.  `None` keeps TeX's default (`\errorstopmode`).
    interaction: Option<Interaction>,
    /// What to write: the scene as SVG, or the page list as DVI.
    target: Target,
    /// Which engine to be: `pdftex` (the default) or `xetex`.
    personality: Personality,
    /// Controls for the PDF writer; ignored by the SVG and DVI targets.
    pdf: PdfOptions,
    /// The pass budget for the fixed-point mode, if `--fixed-point` said.
    fixed_point: Option<usize>,
    /// A directory for persistent content-addressed report artifacts.
    store_dir: Option<PathBuf>,
}

/// PDF writer controls, matching `prelum_pdf::WriteOptions`.
struct PdfOptions {
    /// Compress generated streams with deterministic FlateDecode.
    compress: bool,
    /// The PDF version in the header.
    version: PdfVersion,
    /// The `/Info` document title.
    title: Option<String>,
    /// The `/Info` document author.
    author: Option<String>,
    /// The `/Info` document subject.
    subject: Option<String>,
    /// The `/Info` document keywords.
    keywords: Option<String>,
    /// The `/Info` document creator.
    creator: Option<String>,
    /// The catalog `/Lang` language tag.
    language: Option<String>,
}

impl Default for PdfOptions {
    fn default() -> Self {
        PdfOptions {
            compress: true,
            version: PdfVersion::default(),
            title: None,
            author: None,
            subject: None,
            keywords: None,
            creator: None,
            language: None,
        }
    }
}

/// The PDF header version the CLI accepts.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PdfVersion {
    major: u8,
    minor: u8,
}

impl Default for PdfVersion {
    fn default() -> Self {
        PdfVersion { major: 1, minor: 7 }
    }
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
            interaction: None,
            target: Target::Svg,
            personality: Personality::PdfTeX,
            pdf: PdfOptions::default(),
            fixed_point: None,
            store_dir: None,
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
                other if is_option(other, "--fixed-point") => {
                    let value = required_value(args, &mut at, other, "--fixed-point")?;
                    let passes: usize = value
                        .parse()
                        .map_err(|_| format!("--fixed-point {value} is not a positive integer"))?;
                    if passes == 0 {
                        return Err("--fixed-point needs a positive pass budget".to_string());
                    }
                    options.fixed_point = Some(passes);
                }
                other if is_option(other, "--store-dir") => {
                    let value = required_value(args, &mut at, other, "--store-dir")?;
                    options.store_dir = Some(PathBuf::from(value));
                }
                other if is_option(other, "--pdf-compress") => {
                    let value = required_value(args, &mut at, other, "--pdf-compress")?;
                    options.pdf.compress = match value.as_str() {
                        "on" => true,
                        "off" => false,
                        other => {
                            return Err(format!("--pdf-compress {other} is not on or off"));
                        }
                    };
                }
                "--no-compress-pdf" => options.pdf.compress = false,
                other if is_option(other, "--pdf-version") => {
                    let value = required_value(args, &mut at, other, "--pdf-version")?;
                    options.pdf.version = match value.as_str() {
                        "1.4" => PdfVersion { major: 1, minor: 4 },
                        "1.7" => PdfVersion { major: 1, minor: 7 },
                        "2.0" => PdfVersion { major: 2, minor: 0 },
                        other => {
                            return Err(format!("--pdf-version {other} is not 1.4, 1.7 or 2.0"));
                        }
                    };
                }
                other if is_option(other, "--pdf-title") => {
                    options.pdf.title = Some(required_value(args, &mut at, other, "--pdf-title")?);
                }
                other if is_option(other, "--pdf-author") => {
                    options.pdf.author =
                        Some(required_value(args, &mut at, other, "--pdf-author")?);
                }
                other if is_option(other, "--pdf-subject") => {
                    options.pdf.subject =
                        Some(required_value(args, &mut at, other, "--pdf-subject")?);
                }
                other if is_option(other, "--pdf-keywords") => {
                    options.pdf.keywords =
                        Some(required_value(args, &mut at, other, "--pdf-keywords")?);
                }
                other if is_option(other, "--pdf-creator") => {
                    options.pdf.creator =
                        Some(required_value(args, &mut at, other, "--pdf-creator")?);
                }
                other if is_option(other, "--pdf-language") => {
                    let value = required_value(args, &mut at, other, "--pdf-language")?;
                    validate_language(&value)?;
                    options.pdf.language = Some(value);
                }
                "--lua" => options.lua = true,
                "--lua-replay" => {
                    options.lua_replay = Some(PathBuf::from(take(args, &mut at, "--lua-replay")?));
                }
                "-ini" | "--ini" => options.ini = true,
                other if is_option(other, "-interaction") => {
                    let value = required_value(args, &mut at, other, "-interaction")?;
                    options.interaction = Some(match value.as_str() {
                        "batchmode" | "batch" => Interaction::Batch,
                        "nonstopmode" | "nonstop" => Interaction::Nonstop,
                        "scrollmode" | "scroll" => Interaction::Scroll,
                        "errorstopmode" | "errorstop" => Interaction::ErrorStop,
                        other => {
                            return Err(format!(
                                "-interaction {other} is not batchmode, nonstopmode, scrollmode or errorstopmode"
                            ));
                        }
                    });
                }
                other if is_option(other, "--interaction") => {
                    let value = required_value(args, &mut at, other, "--interaction")?;
                    options.interaction = Some(match value.as_str() {
                        "batchmode" | "batch" => Interaction::Batch,
                        "nonstopmode" | "nonstop" => Interaction::Nonstop,
                        "scrollmode" | "scroll" => Interaction::Scroll,
                        "errorstopmode" | "errorstop" => Interaction::ErrorStop,
                        other => {
                            return Err(format!(
                                "--interaction {other} is not batchmode, nonstopmode, scrollmode or errorstopmode"
                            ));
                        }
                    });
                }
                "-T" => {
                    let target = take(args, &mut at, "-T")?;
                    options.target = match target.as_str() {
                        "svg" => Target::Svg,
                        "dvi" => Target::Dvi,
                        "xdv" => Target::Xdv,
                        "pdf" => Target::Pdf,
                        other => return Err(format!("-T {other} is not a target")),
                    };
                }
                "-" => {
                    if input.is_some() {
                        return Err("more than one input file".to_string());
                    }
                    input = Some(PathBuf::from("-"));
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

/// Whether `argument` is `option` or its `option=value` form.
fn is_option(argument: &str, option: &str) -> bool {
    argument == option
        || argument
            .strip_prefix(option)
            .is_some_and(|rest| rest.starts_with('='))
}

/// The value of `option`, written either as `option value` or `option=value`.
fn option_value(
    args: &[String],
    at: &mut usize,
    argument: &str,
    option: &str,
) -> Result<String, String> {
    if argument == option {
        return take(args, at, option);
    }
    argument
        .strip_prefix(option)
        .and_then(|rest| rest.strip_prefix('='))
        .map(str::to_string)
        .ok_or_else(|| format!("unknown option '{argument}'"))
}

/// A non-empty value for an option.
fn required_value(
    args: &[String],
    at: &mut usize,
    argument: &str,
    option: &str,
) -> Result<String, String> {
    let value = option_value(args, at, argument, option)?;
    if value.is_empty() {
        Err(format!("{option} needs a non-empty value"))
    } else {
        Ok(value)
    }
}

/// Check a BCP 47-shaped language tag before handing it to the PDF catalog.
fn validate_language(tag: &str) -> Result<(), String> {
    let valid = tag.split('-').all(|part| {
        !part.is_empty() && part.len() <= 8 && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
    });
    if valid {
        Ok(())
    } else {
        Err(format!("--pdf-language {tag} is not a language tag"))
    }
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
    // Standard input is read once and buffered, so a fixed-point run can feed
    // the same source to every pass.
    let (path, source) = if options.input == Path::new("-") {
        let mut source = Vec::new();
        if let Err(error) = std::io::stdin().read_to_end(&mut source) {
            eprintln!("prelum: <stdin>: {error}");
            return IO;
        }
        (PathBuf::from("<stdin>"), source)
    } else {
        let path = source_path(&options.input);
        let source = match std::fs::read(&path) {
            Ok(source) => source,
            Err(error) => {
                eprintln!("prelum: {}: {error}", path.display());
                return IO;
            }
        };
        (path, source)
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
    // `\openout` writes where the output goes, so a document that writes its
    // own `.aux` does not scatter files next to the sources.
    let out_dir = options
        .directory
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    let run = RunContext {
        options,
        path: &path,
        source: &source,
        dirs: &dirs,
        inputs: &inputs,
        format_path: format_path.as_deref(),
        out_dir: &out_dir,
    };
    match options.fixed_point {
        None => match run.run_pass() {
            Ok(mut pass) => {
                finish_run(options, &path, &dirs, &inputs, &mut pass.interpreter, pass.stop)
            }
            Err(code) => code,
        },
        Some(budget) => compile_fixed_point(&run, budget),
    }
}

/// One fresh engine and its source, ready for each document pass.
struct RunContext<'a> {
    options: &'a Options,
    path: &'a Path,
    source: &'a [u8],
    dirs: &'a [PathBuf],
    inputs: &'a [PathBuf],
    format_path: Option<&'a Path>,
    out_dir: &'a Path,
}

/// What one pass produced.
struct PassResult {
    interpreter: Interpreter,
    stop: Stop,
}

impl RunContext<'_> {
    /// Build a fresh interpreter for one pass, as TeX builds its tables from
    /// the format or from plain before reading the document.
    fn build_interpreter(
        &self,
        sink: Box<dyn prelum_expand::FileSink>,
    ) -> Result<Interpreter, u8> {
        let mut interpreter = match self.format_path {
            Some(format) => match load_format(format) {
                Ok(interpreter) if interpreter.personality() == self.options.personality => {
                    interpreter
                }
                // A format records the personality that wrote it, and the two
                // are not interchangeable: the primitive table differs, so a
                // pdftex image read by xetex would bind the wrong meanings
                // (docs/08 F10).
                Ok(interpreter) => {
                    eprintln!(
                        "prelum: {} was written by the {} personality, not {}",
                        format.display(),
                        interpreter.personality().name(),
                        self.options.personality.name()
                    );
                    return Err(USAGE);
                }
                Err(code) => return Err(code),
            },
            // iniTeX fills the tables and nothing else: every parameter is zero
            // and every character is "other", which is the state latex.ltx tests
            // for before it trusts the engine (latex.ltx:98).
            None if self.options.ini => Interpreter::with_personality(
                self.options.personality,
                CatcodeTable::initex(),
            ),
            None => {
                Interpreter::plain_with_personality(self.options.personality, CatcodeTable::plain())
            }
        };
        interpreter.set_font_source(Box::new(Files {
            dirs: self.dirs.to_vec(),
            named_fonts: None,
        }));
        interpreter.set_file_source(Box::new(Files {
            dirs: self.inputs.to_vec(),
            named_fonts: None,
        }));
        // `\directlua` is LuaTeX's, and a pdfTeX run leaves it undefined --
        // `latex.ltx` tells the engines apart by that test.  `--lua` defines it
        if self.options.lua {
            #[cfg(feature = "lua")]
            interpreter.set_lua_source(Box::new(LuaHook::new(
                self.inputs,
                self.options
                    .lua_replay
                    .as_deref()
                    .map(replay_reads)
                    .unwrap_or_default(),
                self.options.ini,
            )));
            #[cfg(not(feature = "lua"))]
            {
                eprintln!("prelum: --lua needs a build with the `lua` feature");
                return Err(IO);
            }
        }
        if let Some(mode) = self.options.interaction {
            interpreter
                .expander_mut()
                .eqtb_mut()
                .set_interaction(mode);
        }
        interpreter.set_jobname(&job_name(self.options, self.path));
        interpreter.set_file_sink(sink);
        Ok(interpreter)
    }

    /// Run one complete pass of the document.
    fn run_pass(&self) -> Result<PassResult, u8> {
        let mut interpreter = self.build_interpreter(Box::new(Output {
            dir: self.out_dir.to_path_buf(),
        }))?;
        interpreter.push_source(Box::new(BytesSource::file(
            self.path.to_string_lossy().into_owned(),
            self.source.to_vec(),
        )));
        let stop = interpreter.run();
        Ok(PassResult { interpreter, stop })
    }
}

/// How many entries `collect_document_state` keeps, and the files a later pass
/// reads back.  The four LaTeX reports are always here; the rest are the
/// common list-of-figures/tables/index/hyperref companions.
const AUXILIARY_EXTENSIONS: &[&str] = &[
    "aux", "toc", "bbl", "idx", "lof", "lot", "out", "nav", "snm", "bcf", "glo", "gls",
];

/// Whether `name` is a report file a later TeX pass may read back.
fn is_auxiliary(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            AUXILIARY_EXTENSIONS
                .iter()
                .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        })
}

/// Read the report files currently in `dir` into a deterministic state.
///
/// Names are UTF-8 and sorted, and each file is read as bytes.  A missing
/// directory is an empty state, so a first run in a new output directory
/// starts from nothing.
fn collect_document_state(dir: &Path) -> Result<DocumentState, std::io::Error> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DocumentState::new());
        }
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if is_auxiliary(&name) {
            names.push(name);
        }
    }
    names.sort();
    let mut state = DocumentState::new();
    for name in names {
        match std::fs::read(dir.join(&name)) {
            Ok(bytes) => state.set(name, bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(state)
}

/// Make `dir`'s report files match `state`, touching only files whose bytes
/// differ.  This keeps a memo hit's logical final state on disk.
fn materialize_document_state(dir: &Path, state: &DocumentState) -> Result<(), std::io::Error> {
    if state.is_empty() {
        return Ok(());
    }
    if !dir.as_os_str().is_empty() {
        std::fs::create_dir_all(dir)?;
    }
    for (name, bytes) in state.files() {
        let path = dir.join(name);
        if std::fs::read(&path).ok().as_deref() == Some(bytes) {
            continue;
        }
        std::fs::write(&path, bytes)?;
    }
    Ok(())
}

/// The word for a pass count on the stderr report.
fn passes_word(passes: usize) -> &'static str {
    if passes == 1 {
        "pass"
    } else {
        "passes"
    }
}

/// The name of a target in a cache key.
fn target_name(target: Target) -> &'static str {
    match target {
        Target::Svg => "svg",
        Target::Dvi => "dvi",
        Target::Xdv => "xdv",
        Target::Pdf => "pdf",
    }
}

/// Add an optional string to a cache key without confusing `None` and `Some("")`.
fn key_opt_str(builder: &mut KeyBuilder, tag: &str, value: Option<&str>) {
    builder.bool(tag, value.is_some());
    if let Some(value) = value {
        builder.str(tag, value);
    }
}

/// Add an optional path to a cache key.
fn key_opt_path(builder: &mut KeyBuilder, tag: &str, path: Option<&Path>) {
    builder.bool(tag, path.is_some());
    if let Some(path) = path {
        builder.str(tag, &path.to_string_lossy());
    }
}

/// Add an ordered path list to a cache key.
fn key_paths(builder: &mut KeyBuilder, tag: &str, paths: &[PathBuf]) {
    builder.u64(tag, paths.len() as u64);
    for path in paths {
        builder.str("path", &path.to_string_lossy());
    }
}

/// Digest the names and bytes of a path list; missing files are recorded.
fn file_list_digest(paths: &[PathBuf]) -> Digest {
    let mut hasher = Sha256::new();
    hasher.update(&(paths.len() as u64).to_le_bytes());
    for path in paths {
        let name = path.to_string_lossy();
        hasher.update(&(name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        match std::fs::read(path) {
            Ok(bytes) => {
                hasher.update(&[1]);
                hasher.update(&(bytes.len() as u64).to_le_bytes());
                hasher.update(&bytes);
            }
            Err(_) => hasher.update(&[0]),
        }
    }
    hasher.finish()
}

/// Digest an optional file's name and bytes; missing files are recorded.
fn optional_file_digest(path: Option<&Path>) -> Digest {
    let mut hasher = Sha256::new();
    let Some(path) = path else {
        hasher.update(&[0]);
        return hasher.finish();
    };
    let name = path.to_string_lossy();
    hasher.update(&[1]);
    hasher.update(&(name.len() as u64).to_le_bytes());
    hasher.update(name.as_bytes());
    match std::fs::read(path) {
        Ok(bytes) => {
            hasher.update(&[1]);
            hasher.update(&(bytes.len() as u64).to_le_bytes());
            hasher.update(&bytes);
        }
        Err(_) => hasher.update(&[0]),
    }
    hasher.finish()
}

/// The semantic CLI options that affect a persistent artifact key.
fn artifact_options_digest(run: &RunContext<'_>) -> Digest {
    let options = run.options;
    let mut builder = KeyBuilder::new("prelum.cli.options.v1");
    builder.str("input", &run.path.to_string_lossy());
    key_opt_str(&mut builder, "jobname", options.jobname.as_deref());
    builder.str("target", target_name(options.target));
    builder.bool("ini", options.ini);
    builder.bool("lua", options.lua);
    builder.bool("outlines", options.outlines);
    key_opt_path(&mut builder, "format", run.format_path);
    key_paths(&mut builder, "font_dirs", &options.font_dirs);
    key_paths(&mut builder, "input_dirs", &options.input_dirs);
    key_paths(&mut builder, "map_files", &options.map_files);
    key_paths(&mut builder, "encoding_dirs", &options.encoding_dirs);
    key_opt_path(&mut builder, "lua_replay", options.lua_replay.as_deref());
    builder.bool("pdf_compress", options.pdf.compress);
    builder.u64("pdf_version_major", u64::from(options.pdf.version.major));
    builder.u64("pdf_version_minor", u64::from(options.pdf.version.minor));
    key_opt_str(&mut builder, "pdf_title", options.pdf.title.as_deref());
    key_opt_str(&mut builder, "pdf_author", options.pdf.author.as_deref());
    key_opt_str(&mut builder, "pdf_subject", options.pdf.subject.as_deref());
    key_opt_str(&mut builder, "pdf_keywords", options.pdf.keywords.as_deref());
    key_opt_str(&mut builder, "pdf_creator", options.pdf.creator.as_deref());
    key_opt_str(&mut builder, "pdf_language", options.pdf.language.as_deref());
    builder.u64("fixed_point", options.fixed_point.unwrap_or(0) as u64);
    builder.finish()
}

/// The host date that enters artifact keys; `SOURCE_DATE_EPOCH` or zero.
fn host_date() -> i64 {
    std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

/// The host machine identity that enters artifact keys.
fn host_machine() -> String {
    std::env::var("PRELUM_MACHINE").unwrap_or_else(|_| {
        format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
    })
}

/// Run the fixed-point mode: repeat the document up to `budget` passes and
/// stop when the digest of its written report files stops changing.
fn compile_fixed_point(run: &RunContext<'_>, budget: usize) -> u8 {
    let mut store = match &run.options.store_dir {
        Some(dir) => match store::KeyedStore::open_unbounded(dir) {
            Ok(store) => Some(store),
            Err(error) => {
                eprintln!("prelum: {}: {error}", dir.display());
                return IO;
            }
        },
        None => None,
    };
    let disk_state = match collect_document_state(run.out_dir) {
        Ok(state) => state,
        Err(error) => {
            eprintln!("prelum: {}: {error}", run.out_dir.display());
            return IO;
        }
    };
    let format_version = u64::from(prelum_format::VERSION).to_le_bytes();
    let source_digest = Digest::of(run.source);
    let format_digest = optional_file_digest(run.format_path);
    let map_digest = file_list_digest(&run.options.map_files);
    let replay_digest = optional_file_digest(run.options.lua_replay.as_deref());
    let context = store::KeyContext::new(
        prelum_format::engine_hash(),
        run.options.personality,
        artifact_options_digest(run),
        host_date(),
        host_machine(),
    );
    let report_key = context.key(
        store::REPORT_ARTIFACT_DOMAIN,
        &[
            ("format_version", format_version.as_slice()),
            ("source", source_digest.as_bytes().as_slice()),
            ("initial_reports", disk_state.digest().as_bytes().as_slice()),
            ("format", format_digest.as_bytes().as_slice()),
            ("maps", map_digest.as_bytes().as_slice()),
            ("replay", replay_digest.as_bytes().as_slice()),
        ],
    );
    let cached = store
        .as_ref()
        .and_then(|store| store::load_document_state(store, report_key));
    let initial = match cached {
        Some(cached) => {
            if let Err(error) = materialize_document_state(run.out_dir, &cached) {
                eprintln!("prelum: {}: {error}", run.out_dir.display());
                return IO;
            }
            cached
        }
        None => disk_state,
    };
    let mut memo = DocumentMemo::new(budget);
    let mut results: HashMap<Digest, PassResult> = HashMap::new();
    let mut failure: Option<u8> = None;
    let (state, round) = run_to_fixed_point_memo(initial, budget, &mut memo, |previous| {
        if failure.is_some() {
            return previous.clone();
        }
        match run.run_pass() {
            Ok(pass) => {
                if pass.stop == Stop::EndOfInput {
                    match collect_document_state(run.out_dir) {
                        Ok(next) => {
                            results.insert(next.digest(), pass);
                            next
                        }
                        Err(error) => {
                            eprintln!("prelum: {}: {error}", run.out_dir.display());
                            failure = Some(IO);
                            previous.clone()
                        }
                    }
                } else {
                    // A dump, a fatal error or an unsupported command ends the
                    // run: do not feed its half-written state into another
                    // pass.  Returning the previous state makes the loop stop
                    // after this pass.
                    results.insert(previous.digest(), pass);
                    previous.clone()
                }
            }
            Err(code) => {
                failure = Some(code);
                previous.clone()
            }
        }
    });
    if let Some(code) = failure {
        return code;
    }
    let passes = match round {
        RoundStop::Stable { passes, .. } | RoundStop::Unsettled { passes, .. } => passes,
    };
    let Some(mut pass) = results.remove(&round.digest()) else {
        eprintln!("prelum: the final fixed-point pass result is missing");
        return IO;
    };
    let settled = round.is_stable();
    if pass.stop == Stop::EndOfInput {
        if let Err(error) = materialize_document_state(run.out_dir, &state) {
            eprintln!("prelum: {}: {error}", run.out_dir.display());
            return IO;
        }
        if settled {
            if let Some(store) = &mut store {
                store::save_document_state(store, report_key, &state);
            }
        }
    }
    if pass.stop == Stop::EndOfInput {
        if settled {
            eprintln!(
                "prelum: fixed point reached after {passes} {}",
                passes_word(passes)
            );
        } else {
            eprintln!(
                "prelum: fixed point not reached after {passes} {} (budget {budget})",
                passes_word(passes)
            );
        }
    } else {
        eprintln!("prelum: stopped after {passes} {}", passes_word(passes));
    }
    let outcome = finish_run(
        run.options,
        run.path,
        run.dirs,
        run.inputs,
        &mut pass.interpreter,
        pass.stop,
    );
    if pass.stop == Stop::EndOfInput && !settled && outcome == OK {
        TYPESET
    } else {
        outcome
    }
}

/// Write the final output and log from one completed pass.
fn finish_run(
    options: &Options,
    path: &Path,
    dirs: &[PathBuf],
    inputs: &[PathBuf],
    interpreter: &mut Interpreter,
    stop: Stop,
) -> u8 {
    // `\dump` ends the run so that the host can write the tables
    // (tex.web:20471); there is no page to draw.
    if stop == Stop::Dumped {
        return write_format(options, path, interpreter);
    }

    if options.target == Target::Pdf {
        #[cfg(not(feature = "pdf"))]
        {
            eprintln!("prelum: -T pdf needs a build with the `pdf` feature");
            return IO;
        }
        #[cfg(feature = "pdf")]
        {
            let scene = scene_of(interpreter, inputs);
            let map = font_map_with_run(&options.map_files, interpreter);
            return write_pdf(
                options,
                path,
                &scene,
                dirs,
                &map,
                &options.encoding_dirs,
                &*interpreter,
                stop,
            );
        }
    }

    if options.target != Target::Svg {
        return write_dvi(options, path, interpreter, stop);
    }

    let scene = scene_of(interpreter, inputs);
    let map = font_map_with_run(&options.map_files, interpreter);

    let mut svg = String::new();
    let Some(fonts) = Fonts::load(&scene, dirs, &map, &options.encoding_dirs) else {
        return IO;
    };
    if options.outlines {
        if let Err(error) = prelum_svg::write_outlines(&scene, &fonts, &mut svg) {
            eprintln!("prelum: {error}");
            return TYPESET;
        }
    } else {
        if let Some(name) = fonts.virtual_font() {
            eprintln!(
                "prelum: {} is a virtual font; the embedded mode cannot set it, use --outlines",
                String::from_utf8_lossy(name)
            );
            return IO;
        }
        let warnings = match prelum_svg::write_embedded_fonts(&scene, &fonts, &mut svg) {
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

    let output = output_path(options, path, "svg");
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

    let mut failed = has_error_diagnostic(interpreter);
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
    /// The scene, as PDF.
    Pdf,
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

    fn native_font(&self, font: u16) -> bool {
        self.eqtb
            .font(font)
            .metrics
            .as_ref()
            .is_some_and(|metrics| metrics.open_type().is_some())
    }
}

#[cfg(feature = "pdf")]
#[allow(clippy::too_many_arguments)]
fn write_pdf(
    options: &Options,
    input: &Path,
    scene: &Scene,
    dirs: &[PathBuf],
    map: &prelum_font_tfm::Map,
    encoding_dirs: &[PathBuf],
    interpreter: &Interpreter,
    stop: Stop,
) -> u8 {
    let Some(mut fonts) = Fonts::load(scene, dirs, map, encoding_dirs) else {
        return IO;
    };
    fonts.attach_tfm_widths(interpreter);
    let mut bytes = Vec::new();
    let pdf_state = interpreter.expander().eqtb().pdf();
    let compress = options.pdf.compress
        && interpreter
            .expander()
            .eqtb()
            .int_par(IntPar::PdfCompressLevel)
            > 0;
    let objects: Vec<prelum_pdf::PdfObject> = pdf_state
        .objects
        .iter()
        .map(|(&number, data)| prelum_pdf::PdfObject {
            number,
            stream: pdf_state.stream_objects.contains_key(&number),
            attr: pdf_state
                .stream_objects
                .get(&number)
                .cloned()
                .unwrap_or_default(),
            data: data.clone(),
        })
        .collect();
    let write_options = prelum_pdf::WriteOptions {
        compress,
        version: prelum_pdf::PdfVersion {
            major: options.pdf.version.major,
            minor: options.pdf.version.minor,
        },
        metadata: prelum_pdf::Metadata {
            title: options.pdf.title.clone(),
            author: options.pdf.author.clone(),
            subject: options.pdf.subject.clone(),
            keywords: options.pdf.keywords.clone(),
            creator: options.pdf.creator.clone(),
        },
        language: options.pdf.language.clone(),
        annotations: Vec::new(),
        outlines: Vec::new(),
    };
    if let Err(error) =
        prelum_pdf::write_with_objects(scene, &fonts, &write_options, &objects, &mut bytes)
    {
        eprintln!("prelum: {error}");
        return TYPESET;
    }
    let output = output_path(options, input, "pdf");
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
        log_with(
            &startup_text(options),
            interpreter.transcript(),
            scene.direction_problems(),
        ),
    );
    let mut failed = has_error_diagnostic(interpreter);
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

/// \shipout to DVI or XDV: the page list, not the scene.
fn write_dvi(options: &Options, input: &Path, interpreter: &mut Interpreter, stop: Stop) -> u8 {
    let (format, extension) = match options.target {
        Target::Xdv => (prelum_dvi::DviFormat::Xdv, "xdv"),
        _ => (prelum_dvi::DviFormat::Dvi, "dvi"),
    };
    if !interpreter.pages().is_empty() {
        interpreter.expander_mut().prepare_mag();
    }
    let eqtb = interpreter.expander().eqtb();
    // Every shipped page, hbox or vbox: `ship_out` takes either
    // (tex.web:12738), so filtering to vboxes would drop `\shipout\hbox{x}`.
    let pages = interpreter.pages();
    // The counters each page recorded at shipout, not the ones left at the end
    // of the run (tex.web:12650).
    let counts = interpreter.page_counts();
    let comment = format!("prelum {}", env!("CARGO_PKG_VERSION"));
    let fonts = DviFonts { eqtb };
    let parameters = prelum_dvi::DviParameters {
        mag: eqtb.int_par(IntPar::Mag),
        h_offset: eqtb.dimen_par(DimenPar::HOffset),
        v_offset: eqtb.dimen_par(DimenPar::VOffset),
    };
    let (bytes, problems) = prelum_dvi::write_as_with_problems_and_parameters(
        format,
        pages,
        &fonts,
        comment.as_bytes(),
        counts,
        parameters,
    );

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

    let mut failed = has_error_diagnostic(interpreter);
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
    if has_error_diagnostic(interpreter) {
        TYPESET
    } else {
        OK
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
        None if input == Path::new("<stdin>") => "texput".to_string(),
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
    let (page_width, page_height) =
        if interpreter.personality() == Personality::LuaTeX {
            (
                eqtb.dimen_par(DimenPar::Pagewidth),
                eqtb.dimen_par(DimenPar::Pageheight),
            )
        } else {
            (
                eqtb.dimen_par(DimenPar::PdfPageWidth),
                eqtb.dimen_par(DimenPar::PdfPageHeight),
            )
        };
    let paper = prelum_scene::Paper {
        width: page_width,
        height: page_height,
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
        match page {
            Node::VList(list) => scene.push_page_on_coded(list, &fonts, &spaces, paper),
            Node::HList(block) => {
                scene.push_hbox_page_on_coded(block, &fonts, &spaces, paper);
            }
            _ => {}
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

/// The option maps followed by map lines the run itself added with
/// `\pdfmapfile`/`\pdfmapline`.
fn font_map_with_run(files: &[PathBuf], interpreter: &Interpreter) -> prelum_font_tfm::Map {
    let mut map = font_map(files);
    for line in interpreter.pdf_map_lines() {
        map.parse(line);
    }
    map
}

/// One font the scene draws with: its TeX name, the program file the map
/// names, and the encoding the map names, if it names one.
struct Resolved {
    name: Box<[u8]>,
    file: String,
    encoding: Option<Vec<Option<Box<[u8]>>>>,
    /// pdfTeX map's `SlantFont` shear (0 when absent).
    slant: f64,
    /// pdfTeX map's `ExtendFont` scale (1 when absent).
    extend: f64,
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
                    slant: 0.0,
                    extend: 1.0,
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
                    slant: 0.0,
                    extend: 1.0,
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
    let (slant, extend) = found.map_or((0.0, 1.0), |found| (found.slant, found.extend));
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
        slant,
        extend,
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

/// The programs the scene's fonts need, each read as the format its file
/// names: a Type1 program or an OpenType font.
struct Fonts {
    fonts: Vec<FontEntry>,
    /// TFM widths in 1/1000 em for every code, by font name.  The PDF
    /// writer asks for unused codes in a Type 1 `/Widths` range too.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    widths: HashMap<Vec<u8>, HashMap<u32, f64>>,
}

/// One program: the TeX name it is known by, and what it parsed to.
struct FontEntry {
    name: Box<[u8]>,
    program: Program,
    encoding: Option<Vec<Option<Box<[u8]>>>>,
    /// The program file as read, which the PDF writer embeds.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    bytes: Option<Vec<u8>>,
    /// Whether a glyph's code is a TFM code or an OpenType glyph id, which
    /// is what `--outlines` needs when there is no encoding to map it.
    space: CodeSpace,
    /// pdfTeX map's `SlantFont` shear (0 when absent).
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    slant: f64,
    /// pdfTeX map's `ExtendFont` scale (1 when absent).
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    extend: f64,
}

/// The two outline formats the driver can read.
enum Program {
    /// A virtual font: the glyphs are in its base fonts.
    Virtual(prelum_font_tfm::vf::VirtualFont),
    /// A Type1 charstring program.
    Type1(prelum_type1::Type1),
    /// An OpenType font, whose shape is `glyf` or `CFF `.
    OpenType(Box<OpenType>),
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
        let mut fonts = Fonts {
            fonts: Vec::new(),
            widths: HashMap::new(),
        };
        for resolved in resolve(scene, map, encoding_dirs, dirs)? {
            if let Some(vf) = &resolved.virtual_font {
                fonts.fonts.push(FontEntry {
                    name: resolved.name,
                    program: Program::Virtual(vf.clone()),
                    encoding: None,
                    bytes: None,
                    space: resolved.space,
                    slant: 0.0,
                    extend: 1.0,
                });
                continue;
            }
            let Some(program) = read_named(dirs, &resolved.file) else {
                eprintln!("prelum: cannot find {}", resolved.file);
                return None;
            };
            let (parsed, bytes) = if is_opentype(&resolved.file) {
                match OpenType::parse(&program) {
                    Ok(font) => (Program::OpenType(Box::new(font)), Some(program)),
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
                        (Program::Type1(font), Some(program))
                    }
                    Err(error) => {
                        eprintln!("prelum: {}: {error}", resolved.file);
                        return None;
                    }
                }
            };
            fonts.fonts.push(FontEntry {
                name: resolved.name,
                program: parsed,
                encoding: resolved.encoding,
                bytes,
                space: resolved.space,
                slant: resolved.slant,
                extend: resolved.extend,
            });
        }
        Some(fonts)
    }

    /// Remember the TFM width of every code the engine set each font
    /// from, so `/Widths` covers codes the page did not draw.
    #[cfg(feature = "pdf")]
    fn attach_tfm_widths(&mut self, interpreter: &Interpreter) {
        let eqtb = interpreter.expander().eqtb();
        for index in 0..eqtb.font_count() {
            let font = eqtb.font(u16::try_from(index).unwrap_or(0));
            let Some(metrics) = &font.metrics else {
                continue;
            };
            if metrics.tfm().is_none() || font.size <= 0 {
                continue;
            }
            let mut widths = HashMap::new();
            for code in 0..=255u16 {
                if let Some(info) = metrics.metrics().char_info(code) {
                    widths.insert(
                        u32::from(code),
                        f64::from(info.width) * 1000.0 / f64::from(font.size),
                    );
                }
            }
            self.widths.insert(font.base_name.to_vec(), widths);
        }
    }

    /// The first virtual font the scene names, if any.
    fn virtual_font(&self) -> Option<&[u8]> {
        self.fonts.iter().find_map(|entry| match entry.program {
            Program::Virtual(_) => Some(entry.name.as_ref()),
            _ => None,
        })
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

impl prelum_svg::FontPrograms for Fonts {
    fn program(&self, font: &Font) -> Option<&[u8]> {
        let entry = self
            .fonts
            .iter()
            .find(|entry| entry.name.as_ref() == font.name.as_ref())?;
        match &entry.program {
            Program::Virtual(_) => None,
            Program::Type1(_) | Program::OpenType(_) => entry.bytes.as_deref(),
        }
    }

    fn character(&self, font: &Font, code: u32) -> Option<char> {
        let entry = self
            .fonts
            .iter()
            .find(|entry| entry.name.as_ref() == font.name.as_ref())?;
        match &entry.program {
            Program::Virtual(_) => None,
            Program::Type1(type1) => type1
                .unicode(code)
                .or_else(|| prelum_svg::char_for(code)),
            Program::OpenType(otf) => match &entry.encoding {
                Some(names) => {
                    let name = names.get(code as usize)?.as_deref()?;
                    prelum_type1::unicode(name)
                }
                // A native font's scene code is already a glyph id.  Without
                // the shaped string there is no character to write, so the
                // writer draws the run as outlines.
                None if entry.space == CodeSpace::GlyphId => None,
                None => {
                    let ch = char::from_u32(code)?;
                    otf.glyph_id_for_char(ch)?;
                    Some(ch)
                }
            },
        }
    }

    fn face(
        &self,
        font: &Font,
        id: FontId,
        space: CodeSpace,
        codes: &[u32],
    ) -> Result<Option<prelum_svg::Face>, prelum_svg::Error> {
        let Some(entry) = self
            .fonts
            .iter()
            .find(|entry| entry.name.as_ref() == font.name.as_ref())
        else {
            return Ok(None);
        };
        match &entry.program {
            Program::Virtual(_) => Ok(None),
            Program::Type1(type1) => {
                prelum_svg::woff2_face(type1, &font.name, id, space, codes)
            }
            Program::OpenType(_) => {
                let Some(bytes) = entry.bytes.as_deref() else {
                    return Ok(None);
                };
                let tag = bytes.get(..4).unwrap_or_default();
                let (mime, format) = if tag == b"OTTO" {
                    ("font/otf", "opentype")
                } else if tag == b"\x00\x01\x00\x00" || tag == b"true" || tag == b"typ1" {
                    ("font/ttf", "truetype")
                } else {
                    ("font/otf", "opentype")
                };
                Ok(Some(prelum_svg::Face {
                    mime,
                    format,
                    data: bytes.to_vec(),
                }))
            }
        }
    }
}

#[cfg(feature = "pdf")]
impl prelum_pdf::Fonts for Fonts {
    fn outline(&self, font: &Font, code: u32) -> Option<GlyphPath> {
        <Self as prelum_svg::Glyphs>::outline(self, font, code)
    }

    fn type1_program(&self, font: &Font) -> Option<prelum_pdf::Type1Program<'_>> {
        let entry = self
            .fonts
            .iter()
            .find(|entry| entry.name.as_ref() == font.name.as_ref())?;
        let Program::Type1(type1) = &entry.program else {
            return None;
        };
        let data = entry.bytes.as_deref()?;
        Some(prelum_pdf::Type1Program {
            data,
            encoding: Some(type1.encoding()),
        })
    }

    fn type1_transform(&self, font: &Font) -> Option<(f64, f64)> {
        let entry = self
            .fonts
            .iter()
            .find(|entry| entry.name.as_ref() == font.name.as_ref())?;
        (entry.slant != 0.0 || entry.extend != 1.0).then_some((entry.slant, entry.extend))
    }

    fn type1_width(&self, font: &Font, code: u32) -> Option<f64> {
        self.widths
            .get(font.name.as_ref())
            .and_then(|widths| widths.get(&code).copied())
    }

    fn open_type_program(&self, font: &Font) -> Option<prelum_pdf::OpenTypeProgram<'_>> {
        let entry = self
            .fonts
            .iter()
            .find(|entry| entry.name.as_ref() == font.name.as_ref())?;
        let Program::OpenType(_) = &entry.program else {
            return None;
        };
        let data = entry.bytes.as_deref()?;
        Some(prelum_pdf::OpenTypeProgram { data })
    }

    fn open_type_glyph_id(&self, font: &Font, code: u32) -> Option<u16> {
        let entry = self
            .fonts
            .iter()
            .find(|entry| entry.name.as_ref() == font.name.as_ref())?;
        open_type_glyph(entry, code)
    }

    fn open_type_glyph_name(&self, font: &Font, glyph: u16) -> Option<&[u8]> {
        let entry = self
            .fonts
            .iter()
            .find(|entry| entry.name.as_ref() == font.name.as_ref())?;
        let Program::OpenType(otf) = &entry.program else {
            return None;
        };
        otf.glyph_name(glyph)
    }
}

/// The glyph an OpenType program uses for a code in the scene's code space.
fn open_type_glyph(entry: &FontEntry, code: u32) -> Option<u16> {
    let Program::OpenType(otf) = &entry.program else {
        return None;
    };
    match &entry.encoding {
        Some(names) => otf.glyph_id(names.get(code as usize)?.as_deref()?),
        // A native page's code is already the glyph id; there is no cmap
        // step and no encoding file to consult.
        None if entry.space == CodeSpace::GlyphId => u16::try_from(code).ok(),
        None => otf.glyph_id_for_char(char::from_u32(code)?),
    }
}

/// A glyph from one program, at the font's size.
fn outline_of(entry: &FontEntry, size: i32, code: u32) -> Option<GlyphPath> {
    match &entry.program {
        Program::Virtual(_) => None,
        Program::Type1(type1) => type1.outline(code, size).ok().flatten(),
        Program::OpenType(otf) => {
            let glyph = open_type_glyph(entry, code)?;
            otf.outline(glyph, size).ok().flatten()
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
        if let Some(raw) = latin1_path(file) {
            if let Ok(data) = std::fs::read(dir.join(raw)) {
                return Some(data);
            }
        }
    }
    None
}

/// A legacy TeX engine (pdftex/etex) stores a file name as bytes 0--255 in
/// a `str`; on Unix that is the raw path, not its UTF-8 re-encoding.  A
/// Unicode engine already passes a real scalar name and is found directly.
#[cfg(unix)]
fn latin1_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut bytes = Vec::with_capacity(name.len());
    for ch in name.chars() {
        let code = u32::from(ch);
        if code > 0xFF {
            return None;
        }
        bytes.push(code as u8);
    }
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

#[cfg(not(unix))]
fn latin1_path(_name: &str) -> Option<PathBuf> {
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
        let path = self.dir.join(name);
        if let Some(parent) = path.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                return false;
            }
        }
        std::fs::write(path, text).is_ok()
    }
}

/// One installed OpenType face discovered by `\font\x=name:...`.
#[derive(Clone, Debug)]
struct NamedFont {
    path: PathBuf,
    family: String,
    typographic_family: Option<String>,
    subfamily: String,
}

/// The metric files, by name.
struct Files {
    dirs: Vec<PathBuf>,
    named_fonts: Option<Vec<NamedFont>>,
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

    /// Resolve a LuaTeX `name:` family through the OpenType `name` tables
    /// of the fonts in the search path.  Style suffixes are fontspec's
    /// `B`, `I` and `BI`; the 10-point optical size of the Latin Modern
    /// families is preferred, which is the face luaotfload picks at 10pt.
    fn read_named_font(&mut self, family: &str, style: Option<&str>) -> Option<Vec<u8>> {
        if self.named_fonts.is_none() {
            self.named_fonts = Some(scan_named_fonts(&self.dirs));
        }
        let style = style.unwrap_or("");
        let want_bold = style.contains('B') || style.eq_ignore_ascii_case("bold");
        let want_italic = style.contains('I') || style.eq_ignore_ascii_case("italic");
        let mut best: Option<(usize, &PathBuf)> = None;
        for font in self.named_fonts.as_ref()? {
            let family_matches = font.family.eq_ignore_ascii_case(family)
                || font
                    .typographic_family
                    .as_deref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(family));
            if !family_matches {
                continue;
            }
            let sub = font.subfamily.to_ascii_lowercase();
            let bold = sub.contains("bold");
            let italic = sub.contains("italic") || sub.contains("oblique");
            if bold != want_bold || italic != want_italic {
                continue;
            }
            let file = font
                .path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            let rank = usize::from(!file.contains("10"));
            let better = match best {
                Some((best_rank, _)) => rank < best_rank,
                None => true,
            };
            if better {
                best = Some((rank, &font.path));
            }
        }
        std::fs::read(best?.1).ok()
    }
}

/// Scan the search path's OpenType fonts and their family/subfamily names.
fn scan_named_fonts(dirs: &[PathBuf]) -> Vec<NamedFont> {
    let mut seen = std::collections::HashSet::new();
    let mut fonts = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let extension = path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_lowercase);
            if !matches!(extension.as_deref(), Some("otf" | "ttf")) {
                continue;
            }
            if !seen.insert(path.clone()) {
                continue;
            }
            let Ok(data) = std::fs::read(&path) else {
                continue;
            };
            let Some(names) = font_name_table(&data) else {
                continue;
            };
            let Some(family) = names.family else {
                continue;
            };
            fonts.push(NamedFont {
                path,
                family,
                typographic_family: names.typographic_family,
                subfamily: names.subfamily.unwrap_or_default(),
            });
        }
    }
    fonts.sort_by(|a, b| a.path.cmp(&b.path));
    fonts
}

struct FontNames {
    family: Option<String>,
    subfamily: Option<String>,
    typographic_family: Option<String>,
}

/// Read name IDs 1, 2 and 16 from an sfnt `name` table.
fn font_name_table(data: &[u8]) -> Option<FontNames> {
    if data.len() < 12 {
        return None;
    }
    let count = usize::from(u16::from_be_bytes([data[4], data[5]]));
    let mut table = None;
    for index in 0..count {
        let record = 12 + index * 16;
        if record + 16 > data.len() {
            break;
        }
        if &data[record..record + 4] == b"name" {
            let offset = u32::from_be_bytes(data[record + 8..record + 12].try_into().ok()?) as usize;
            let length =
                u32::from_be_bytes(data[record + 12..record + 16].try_into().ok()?) as usize;
            table = data.get(offset..offset.checked_add(length)?);
            break;
        }
    }
    let table = table?;
    if table.len() < 6 {
        return None;
    }
    let count = usize::from(u16::from_be_bytes([table[2], table[3]]));
    let strings = usize::from(u16::from_be_bytes([table[4], table[5]]));
    let mut names = FontNames {
        family: None,
        subfamily: None,
        typographic_family: None,
    };
    for index in 0..count {
        let record = 6 + index * 12;
        if record + 12 > table.len() {
            break;
        }
        let platform = u16::from_be_bytes([table[record], table[record + 1]]);
        let language = u16::from_be_bytes([table[record + 4], table[record + 5]]);
        let name_id = u16::from_be_bytes([table[record + 6], table[record + 7]]);
        let length = usize::from(u16::from_be_bytes([table[record + 8], table[record + 9]]));
        let offset = usize::from(u16::from_be_bytes([table[record + 10], table[record + 11]]));
        let Some(start) = strings.checked_add(offset) else {
            continue;
        };
        let Some(bytes) = table.get(start..start.checked_add(length)?) else {
            continue;
        };
        let value = match platform {
            3 | 0 => decode_utf16_be(bytes),
            1 => Some(bytes.iter().map(|&byte| char::from(byte)).collect()),
            _ => None,
        };
        let Some(value) = value else {
            continue;
        };
        let preferred = platform == 3 && language == 0x0409;
        let assign = |slot: &mut Option<String>| {
            if slot.is_none() || preferred {
                *slot = Some(value.clone());
            }
        };
        match name_id {
            1 => assign(&mut names.family),
            2 => assign(&mut names.subfamily),
            16 => assign(&mut names.typographic_family),
            _ => {}
        }
    }
    Some(names)
}

fn decode_utf16_be(bytes: &[u8]) -> Option<String> {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect();
    Some(char::decode_utf16(units).filter_map(Result::ok).collect())
}

/// The spellings kpathsea tries for an input file: the name with `.tex`
/// added when it has no extension, and the name without the extension; an
/// extension other than `.tex` tries the name itself first and then with
/// `.tex` appended.  A leading period counts as an extension, so `.tex`
/// names that file and not `.tex.tex` (tex.web:10374, kpathsea's
/// `kpathsea_find_file`).
fn tex_candidates(name: &str) -> Vec<String> {
    let file = name.rsplit(['/', '\\', ':']).next().unwrap_or(name);
    if !file.contains('.') {
        vec![prelum_expand::tex_file_name(name), name.to_string()]
    } else if file.ends_with(".tex") {
        vec![name.to_string()]
    } else {
        vec![name.to_string(), format!("{name}.tex")]
    }
}

/// Whether kpathsea treats a name as absolute or explicitly relative
/// (`absolute.c`): a leading `/`, a drive/UNC prefix, or `./` / `../`.
/// Those bypass the search path; `sub/file.sty` stays a search-path item.
fn is_explicit_path(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.first() == Some(&b'/') {
        return true;
    }
    if name.starts_with("./") || name.starts_with("../") {
        return true;
    }
    if name.starts_with("\\\\") {
        return true;
    }
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// The first candidate `name` that exists, with its bytes and the candidate
/// name the engine traces.
fn resolve_named(dirs: &[PathBuf], name: &str) -> Option<(String, Vec<u8>)> {
    let explicit = is_explicit_path(name);
    for candidate in tex_candidates(name) {
        if explicit {
            if let Ok(data) = std::fs::read(&candidate) {
                return Some((candidate, data));
            }
            if let Some(raw) = latin1_path(&candidate) {
                if let Ok(data) = std::fs::read(raw) {
                    return Some((candidate, data));
                }
            }
            continue;
        }
        for dir in dirs {
            if let Ok(data) = std::fs::read(dir.join(&candidate)) {
                return Some((candidate, data));
            }
            if let Some(raw) = latin1_path(&candidate) {
                if let Ok(data) = std::fs::read(dir.join(raw)) {
                    return Some((candidate, data));
                }
            }
        }
    }
    None
}

impl FileSource for Files {
    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        resolve_named(&self.dirs, name).map(|(_, bytes)| bytes)
    }

    fn read_resolved(&mut self, name: &str) -> Option<(String, Vec<u8>)> {
        resolve_named(&self.dirs, name)
    }

    fn pipe(&mut self, command: &str) -> Option<Vec<u8>> {
        #[cfg(unix)]
        {
            let mut paths = vec![String::from(".")];
            for directory in &self.dirs {
                let text = directory.to_string_lossy();
                if text != "." && !paths.iter().any(|path| path == &text) {
                    paths.push(text.into_owned());
                }
            }
            let texinputs = paths.join(":");
            let output = std::process::Command::new("sh")
                .arg("-c")
                .arg(command)
                .env("TEXINPUTS", texinputs)
                .output()
                .ok()?;
            Some(output.stdout)
        }
        #[cfg(not(unix))]
        {
            let _ = command;
            None
        }
    }

    fn modified(&mut self, name: &str) -> Option<std::time::SystemTime> {
        let explicit = is_explicit_path(name);
        for candidate in tex_candidates(name) {
            if explicit {
                if let Some(time) = std::fs::metadata(&candidate)
                    .ok()
                    .and_then(|metadata| metadata.modified().ok())
                {
                    return Some(time);
                }
                if let Some(raw) = latin1_path(&candidate) {
                    if let Some(time) = std::fs::metadata(raw)
                        .ok()
                        .and_then(|metadata| metadata.modified().ok())
                    {
                        return Some(time);
                    }
                }
                continue;
            }
            for dir in &self.dirs {
                if let Some(time) = std::fs::metadata(dir.join(&candidate))
                    .ok()
                    .and_then(|metadata| metadata.modified().ok())
                {
                    return Some(time);
                }
                if let Some(raw) = latin1_path(&candidate) {
                    if let Some(time) = std::fs::metadata(dir.join(raw))
                        .ok()
                        .and_then(|metadata| metadata.modified().ok())
                    {
                        return Some(time);
                    }
                }
            }
        }
        None
    }
}

/// The host hooks backing the LuaTeX libraries in `\directlua`.
#[cfg(feature = "lua")]
mod cli_lua_host {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;

    use prelum_expand::eqtb::{
        Code, Glue, ATTRIBUTE_BASE, REGISTERS, UNUSED_ATTRIBUTE,
    };
    use prelum_input::Catcode;
    use prelum_expand::{LuaHostChanges, LuaHostSnapshot, Meaning};
    use prelum_lua::{
        GlueSpec, Host, PdfValue, TexKind, TexRegister, TexValue, TokenData, TokenScanRequest,
        TokenScanValue,
    };

    #[derive(Clone, Copy, Debug)]
    pub(super) struct HostToken {
        pub(super) meaning: Meaning,
    }

    #[derive(Default)]
    pub(super) struct HostState {
        pub(super) snapshot_tokens: prelum_expand::LuaTokenSnapshot,
        pub(super) counts: BTreeMap<u16, i32>,
        pub(super) attributes: BTreeMap<u16, i32>,
        pub(super) dimens: BTreeMap<u16, i32>,
        pub(super) skips: BTreeMap<u16, GlueSpec>,
        pub(super) mu_skips: BTreeMap<u16, GlueSpec>,
        pub(super) catcodes: Vec<u8>,
        pub(super) catcode_tables: Vec<u16>,
        pub(super) cur_font: u16,
        pub(super) mode: i64,
        pub(super) lower: Vec<i32>,
        pub(super) upper: Vec<i32>,
        pub(super) sfcode: Vec<i32>,
        pub(super) mathcode: Vec<i32>,
        pub(super) delcode: Vec<i32>,
        pub(super) int_pars: BTreeMap<String, i32>,
        pub(super) dimen_pars: BTreeMap<String, i32>,
        pub(super) glue_pars: BTreeMap<String, GlueSpec>,
        pub(super) changes: LuaHostChanges,
    }

    fn glue_spec(glue: Glue) -> GlueSpec {
        GlueSpec {
            width: i64::from(glue.width),
            stretch: i64::from(glue.stretch),
            shrink: i64::from(glue.shrink),
            stretch_order: i64::from(glue.stretch_order),
            shrink_order: i64::from(glue.shrink_order),
        }
    }

    fn expand_glue(glue: GlueSpec) -> Glue {
        Glue {
            width: glue.width as i32,
            stretch: glue.stretch as i32,
            stretch_order: glue.stretch_order.clamp(0, 3) as u8,
            shrink: glue.shrink as i32,
            shrink_order: glue.shrink_order.clamp(0, 3) as u8,
        }
    }

    fn command_id(name: &str) -> i32 {
        prelum_lua::token_command_id(name).unwrap_or(133)
    }

    pub(super) fn token_data(name: &str, token: HostToken) -> TokenData {
        let meaning = token.meaning;
        let protected = matches!(
            meaning,
            Meaning::LuaCall {
                expandable: false,
                ..
            }
        );
        let (command, index, mode) = match meaning {
            Meaning::Undefined => (command_id("undefined_cs"), -1, 0),
            Meaning::Relax => (command_id("relax"), 0, 0),
            Meaning::Macro(_) => (command_id("call"), 0, 0),
            Meaning::Primitive(primitive) => {
                let primitive_name = String::from_utf8_lossy(primitive.name());
                let command = prelum_lua::token_command_id(&primitive_name)
                    .unwrap_or_else(|| command_id("call"));
                (command, 0, 0)
            }
            Meaning::Count(register) => {
                if register >= ATTRIBUTE_BASE {
                    let index = i32::from(register - ATTRIBUTE_BASE);
                    (command_id("assign_attr"), index, index)
                } else {
                    let index = i32::from(register);
                    (command_id("assign_int"), index, index)
                }
            }
            Meaning::Dimen(register) => {
                let index = i32::from(register);
                (command_id("assign_dimen"), index, index)
            }
            Meaning::Skip(register) => {
                let index = i32::from(register);
                (command_id("assign_glue"), index, index)
            }
            Meaning::MuSkip(register) => {
                let index = i32::from(register);
                (command_id("assign_mu_glue"), index, index)
            }
            Meaning::Toks(register) => {
                let index = i32::from(register);
                (command_id("assign_toks"), index, index)
            }
            Meaning::Font(font) => (command_id("set_font"), i32::from(font), i32::from(font)),
            Meaning::Char(ch) => {
                let index = ch as i32;
                (command_id("char_given"), index, index)
            }
            Meaning::CharToken { ch, cat } => {
                let name = match cat.as_u8() {
                    10 => "spacer",
                    11 => "letter",
                    _ => "other_char",
                };
                let index = ch as i32;
                (command_id(name), index, index)
            }
            Meaning::MathChar(value) => (
                command_id("math_given"),
                value as i32,
                value as i32,
            ),
            Meaning::UMathChar(value) => (
                command_id("math_given"),
                value as i32,
                value as i32,
            ),
            Meaning::IntPar(_) => (command_id("assign_int"), 0, 0),
            Meaning::DimenPar(_) => (command_id("assign_dimen"), 0, 0),
            Meaning::GluePar(_) => (command_id("assign_glue"), 0, 0),
            Meaning::ToksPar(_) => (command_id("assign_toks"), 0, 0),
            Meaning::LuaCall { id, expandable } => {
                let command = if expandable {
                    command_id("lua_expandable_call")
                } else {
                    command_id("lua_call")
                };
                (command, id, id)
            }
        };
        TokenData {
            command,
            index,
            mode,
            csname: Some(name.to_string()),
            active: false,
            protected,
        }
    }

    fn pushed_token(token: &TokenData) -> Option<prelum_expand::LuaPushToken> {
        if let Some(name) = &token.csname {
            return Some(prelum_expand::LuaPushToken::Cs {
                name: name.clone(),
                active: token.active,
            });
        }
        if token.command == command_id("char_given") {
            let ch = u32::try_from(token.index)
                .ok()
                .and_then(char::from_u32)?;
            return Some(prelum_expand::LuaPushToken::CharGiven(ch));
        }
        if let Ok(command) = u8::try_from(token.command) {
            if let Some(cat) = Catcode::from_u8(command) {
                if let Some(ch) = u32::try_from(token.index)
                    .ok()
                    .and_then(char::from_u32)
                {
                    return Some(prelum_expand::LuaPushToken::Char {
                        ch,
                        cat: cat.as_u8(),
                    });
                }
            }
        }
        None
    }

    impl HostState {
        pub(super) fn from_snapshot(snapshot: LuaHostSnapshot) -> HostState {
            let mut state = HostState {
                snapshot_tokens: snapshot.tokens,
                ..HostState::default()
            };
            state.counts = snapshot.counts.into_iter().collect();
            state.attributes = snapshot.attributes.into_iter().collect();
            state.dimens = snapshot.dimens.into_iter().collect();
            state.skips = snapshot
                .skips
                .into_iter()
                .map(|(index, value)| (index, glue_spec(value)))
                .collect();
            state.mu_skips = snapshot
                .mu_skips
                .into_iter()
                .map(|(index, value)| (index, glue_spec(value)))
                .collect();
            state.catcodes = snapshot.catcodes;
            state.catcode_tables = snapshot.catcode_tables;
            state.cur_font = snapshot.cur_font;
            state.mode = snapshot.mode;
            state.lower = snapshot.lower;
            state.upper = snapshot.upper;
            state.sfcode = snapshot.sfcode;
            state.mathcode = snapshot.mathcode;
            state.delcode = snapshot.delcode;
            state.int_pars = snapshot.int_pars.into_iter().collect();
            state.dimen_pars = snapshot.dimen_pars.into_iter().collect();
            state.glue_pars = snapshot
                .glue_pars
                .into_iter()
                .map(|(name, glue)| (name, glue_spec(glue)))
                .collect();
            state
        }

        /// The current meaning of a name: the latest change in this chunk,
        /// else the snapshot entry.
        fn lookup_meaning(&self, name: &str) -> Option<Meaning> {
            for (entry, meaning, _) in self.changes.tokens.iter().rev() {
                if entry == name {
                    return Some(*meaning);
                }
            }
            self.snapshot_tokens.lookup(name.as_bytes())
        }

        fn hashtokens(&self) -> Vec<String> {
            self.snapshot_tokens.hashtokens()
        }

        fn resolve_index(&self, kind: TexKind, register: &TexRegister) -> Result<u16, String> {
            match register {
                TexRegister::Index(index) => {
                    let index = u16::try_from(*index)
                        .ok()
                        .filter(|index| usize::from(*index) < REGISTERS)
                        .ok_or_else(|| format!("{} register {} out of range", kind.name(), index))?;
                    Ok(index)
                }
                TexRegister::Name(name) => {
                    let Some(meaning) = self.lookup_meaning(name) else {
                        return Err(format!("{} register '{name}' is undefined", kind.name()));
                    };
                    match (kind, meaning) {
                        (TexKind::Count, Meaning::Count(index)) if index < ATTRIBUTE_BASE => {
                            Ok(index)
                        }
                        (TexKind::Attribute, Meaning::Count(index))
                            if index >= ATTRIBUTE_BASE =>
                        {
                            Ok(index - ATTRIBUTE_BASE)
                        }
                        (TexKind::Dimen, Meaning::Dimen(index)) => Ok(index),
                        (TexKind::Skip | TexKind::Glue, Meaning::Skip(index)) => Ok(index),
                        (TexKind::MuSkip | TexKind::MuGlue, Meaning::MuSkip(index)) => Ok(index),
                        (TexKind::Toks, Meaning::Toks(index)) => Ok(index),
                        _ => Err(format!(
                            "control sequence '{name}' is not a {} register",
                            kind.name()
                        )),
                    }
                }
            }
        }

        fn lookup_int(&self, values: &[i32], index: u16, default: i32) -> i32 {
            values.get(usize::from(index)).copied().unwrap_or(default)
        }

        fn get_register(
            &self,
            kind: TexKind,
            register: &TexRegister,
        ) -> Result<TexValue, String> {
            if matches!(kind, TexKind::Nest) {
                if matches!(register, TexRegister::Name(name) if name == "top") {
                    return Ok(TexValue::Map(vec![(
                        "mode".to_string(),
                        TexValue::Int(self.mode),
                    )]));
                }
                return Ok(TexValue::Nil);
            }
            let index = self.resolve_index(kind, register)?;
            let value = match kind {
                TexKind::Count => {
                    TexValue::Int(i64::from(self.counts.get(&index).copied().unwrap_or(0)))
                }
                TexKind::Attribute => TexValue::Int(i64::from(
                    self.attributes
                        .get(&index)
                        .copied()
                        .unwrap_or(UNUSED_ATTRIBUTE),
                )),
                TexKind::Dimen => {
                    TexValue::Int(i64::from(self.dimens.get(&index).copied().unwrap_or(0)))
                }
                TexKind::Skip | TexKind::Glue => {
                    TexValue::Glue(self.skips.get(&index).copied().unwrap_or_default())
                }
                TexKind::MuSkip | TexKind::MuGlue => {
                    TexValue::Glue(self.mu_skips.get(&index).copied().unwrap_or_default())
                }
                TexKind::Catcode => TexValue::Int(i64::from(
                    self.catcodes
                        .get(usize::from(index))
                        .copied()
                        .unwrap_or(12),
                )),
                TexKind::Lccode => {
                    TexValue::Int(i64::from(self.lookup_int(&self.lower, index, 0)))
                }
                TexKind::Uccode => {
                    TexValue::Int(i64::from(self.lookup_int(&self.upper, index, 0)))
                }
                TexKind::Sfcode => {
                    TexValue::Int(i64::from(self.lookup_int(&self.sfcode, index, 1000)))
                }
                TexKind::Mathcode => {
                    TexValue::Int(i64::from(self.lookup_int(&self.mathcode, index, 0)))
                }
                TexKind::Delcode => {
                    TexValue::Int(i64::from(self.lookup_int(&self.delcode, index, 0)))
                }
                TexKind::Toks => TexValue::Nil,
                TexKind::Box => {
                    return Err("tex.box is handled by the interpreter's handle boundary".to_string())
                }
                TexKind::List | TexKind::Nest => TexValue::Nil,
            };
            Ok(value)
        }

        fn set_register(
            &mut self,
            kind: TexKind,
            register: &TexRegister,
            value: TexValue,
            global: bool,
        ) -> Result<(), String> {
            let index = self.resolve_index(kind, register)?;
            match kind {
                TexKind::Count => {
                    let TexValue::Int(number) = value else {
                        return Err("integer expected".to_string());
                    };
                    let number = i32::try_from(number).map_err(|_| "count out of range".to_string())?;
                    self.counts.insert(index, number);
                    self.changes.counts.push((index, number, global));
                }
                TexKind::Attribute => {
                    let TexValue::Int(number) = value else {
                        return Err("integer expected".to_string());
                    };
                    let number = i32::try_from(number).map_err(|_| "attribute out of range".to_string())?;
                    self.attributes.insert(index, number);
                    self.changes.attributes.push((index, number, global));
                }
                TexKind::Dimen => {
                    let TexValue::Int(number) = value else {
                        return Err("integer expected".to_string());
                    };
                    let number = i32::try_from(number).map_err(|_| "dimen out of range".to_string())?;
                    self.dimens.insert(index, number);
                    self.changes.dimens.push((index, number, global));
                }
                TexKind::Skip | TexKind::Glue => {
                    let TexValue::Glue(glue) = value else {
                        return Err("glue specification expected".to_string());
                    };
                    self.skips.insert(index, glue);
                    self.changes.skips.push((index, expand_glue(glue), global));
                }
                TexKind::MuSkip | TexKind::MuGlue => {
                    let TexValue::Glue(glue) = value else {
                        return Err("glue specification expected".to_string());
                    };
                    self.mu_skips.insert(index, glue);
                    self.changes.mu_skips.push((index, expand_glue(glue), global));
                }
                TexKind::Catcode => {
                    let TexValue::Int(number) = value else {
                        return Err("integer expected".to_string());
                    };
                    let cat = u8::try_from(number.clamp(0, 15)).unwrap_or(12);
                    if let Some(slot) = self.catcodes.get_mut(usize::from(index)) {
                        *slot = cat;
                    }
                    self.changes.catcodes.push((u32::from(index), cat, global));
                }
                TexKind::Lccode | TexKind::Uccode | TexKind::Sfcode | TexKind::Mathcode | TexKind::Delcode => {
                    let TexValue::Int(number) = value else {
                        return Err("integer expected".to_string());
                    };
                    let number = i32::try_from(number).map_err(|_| "code out of range".to_string())?;
                    let (table, code) = match kind {
                        TexKind::Lccode => (&mut self.lower, Code::Lower),
                        TexKind::Uccode => (&mut self.upper, Code::Upper),
                        TexKind::Sfcode => (&mut self.sfcode, Code::SpaceFactor),
                        TexKind::Mathcode => (&mut self.mathcode, Code::Math),
                        _ => (&mut self.delcode, Code::Delimiter),
                    };
                    if let Some(slot) = table.get_mut(usize::from(index)) {
                        *slot = number;
                    }
                    self.changes.codes.push((code, u32::from(index), number, global));
                }
                TexKind::Toks | TexKind::Box | TexKind::List | TexKind::Nest => {
                    return Err(format!("tex.{} is not host-settable", kind.name()));
                }
            }
            Ok(())
        }
    }

    pub(super) struct CliLuaHost {
        pub(super) state: Rc<RefCell<HostState>>,
    }

    impl Host for CliLuaHost {
        fn font_current(&mut self) -> i64 {
            i64::from(self.state.borrow().cur_font)
        }

        fn node_write(
            &mut self,
            _nodes: &[prelum_lua::NodeSnapshot],
        ) -> Result<(), String> {
            Ok(())
        }

        fn tex_catcode_table_valid(&mut self, table: i64) -> bool {
            let Ok(table) = u16::try_from(table) else {
                return false;
            };
            self.state.borrow().catcode_tables.contains(&table)
        }

        fn tex_get(&mut self, kind: TexKind, register: &TexRegister) -> Result<TexValue, String> {
            self.state.borrow().get_register(kind, register)
        }

        fn tex_get_named(&mut self, name: &str) -> Result<TexValue, String> {
            let state = self.state.borrow();
            if let Some(&value) = state.int_pars.get(name) {
                return Ok(TexValue::Int(i64::from(value)));
            }
            if let Some(&value) = state.dimen_pars.get(name) {
                return Ok(TexValue::Int(i64::from(value)));
            }
            if let Some(&value) = state.glue_pars.get(name) {
                return Ok(TexValue::Glue(value));
            }
            Err(format!("prelum-lua: unknown eqtb name '{name}'"))
        }

        fn tex_set_named(&mut self, name: &str, value: TexValue) -> Result<(), String> {
            let mut state = self.state.borrow_mut();
            if state.int_pars.contains_key(name) {
                let TexValue::Int(number) = value else {
                    return Err("integer expected".to_string());
                };
                let number = i32::try_from(number).map_err(|_| "value out of range".to_string())?;
                state.int_pars.insert(name.to_string(), number);
                state.changes.int_pars.push((name.to_string(), number, false));
                return Ok(());
            }
            if state.dimen_pars.contains_key(name) {
                let TexValue::Int(number) = value else {
                    return Err("integer expected".to_string());
                };
                let number = i32::try_from(number).map_err(|_| "value out of range".to_string())?;
                state.dimen_pars.insert(name.to_string(), number);
                state.changes.dimen_pars.push((name.to_string(), number, false));
                return Ok(());
            }
            if state.glue_pars.contains_key(name) {
                let TexValue::Glue(glue) = value else {
                    return Err("glue specification expected".to_string());
                };
                state.glue_pars.insert(name.to_string(), glue);
                state.changes.glue_pars.push((
                    name.to_string(),
                    expand_glue(glue),
                    false,
                ));
                return Ok(());
            }
            Err(format!("prelum-lua: unknown eqtb name '{name}'"))
        }

        fn tex_set(
            &mut self,
            kind: TexKind,
            register: &TexRegister,
            value: TexValue,
        ) -> Result<(), String> {
            self.state
                .borrow_mut()
                .set_register(kind, register, value, false)
        }

        fn tex_set_global(
            &mut self,
            kind: TexKind,
            register: &TexRegister,
            value: TexValue,
            global: bool,
            _protected: bool,
        ) -> Result<(), String> {
            self.state
                .borrow_mut()
                .set_register(kind, register, value, global)
        }

        fn tex_hashtokens(&mut self) -> Result<Vec<String>, String> {
            Ok(self.state.borrow().hashtokens())
        }

        fn tex_get_local_level(&mut self) -> Result<i64, String> {
            Ok(0)
        }

        fn tex_forcehmode(&mut self, _leave_hmode: bool) -> Result<i64, String> {
            Ok(0)
        }

        fn tex_show_context(&mut self) -> Result<(), String> {
            Ok(())
        }

        fn token_lookup(&mut self, name: &str) -> Result<Option<TokenData>, String> {
            let state = self.state.borrow();
            Ok(state
                .lookup_meaning(name)
                .map(|meaning| token_data(name, HostToken { meaning })))
        }

        fn token_set_char(
            &mut self,
            name: &str,
            value: i64,
            global: bool,
        ) -> Result<(), String> {
            if value < 0 {
                return Ok(());
            }
            let ch = u32::try_from(value)
                .ok()
                .and_then(char::from_u32)
                .unwrap_or('\0');
            let meaning = Meaning::Char(ch);
            let mut state = self.state.borrow_mut();
            state.changes.tokens.push((name.to_string(), meaning, global));
            Ok(())
        }

        fn token_set_lua(
            &mut self,
            name: &str,
            index: i64,
            global: bool,
            protected: bool,
        ) -> Result<(), String> {
            let id = i32::try_from(index).map_err(|_| "luacall: invalid number".to_string())?;
            let meaning = Meaning::LuaCall {
                id,
                expandable: !protected,
            };
            let mut state = self.state.borrow_mut();
            state.changes.tokens.push((name.to_string(), meaning, global));
            Ok(())
        }

        fn token_is_defined(&mut self, name: &str, global: bool) -> Result<bool, String> {
            let state = self.state.borrow();
            let Some(meaning) = state.lookup_meaning(name) else {
                return Ok(false);
            };
            if global {
                return Ok(true);
            }
            Ok(meaning != Meaning::Undefined)
        }

        fn token_set_macro(
            &mut self,
            table: Option<i64>,
            name: &str,
            value: &str,
            global: bool,
        ) -> Result<(), String> {
            self.state.borrow_mut().changes.macros.push(prelum_expand::LuaMacroBody {
                table: table.and_then(|table| i32::try_from(table).ok()),
                name: name.to_string(),
                text: value.to_string(),
                global,
            });
            Ok(())
        }

        fn token_put_next(&mut self, tokens: &[TokenData]) -> Result<(), String> {
            let batch: Vec<prelum_expand::LuaPushToken> = tokens
                .iter()
                .filter_map(pushed_token)
                .collect();
            if !batch.is_empty() {
                self.state
                    .borrow_mut()
                    .changes
                    .pushed_tokens
                    .push(batch);
            }
            Ok(())
        }

        fn token_scan(&mut self, request: &TokenScanRequest) -> Result<TokenScanValue, String> {
            Err(format!("prelum-lua: {} requires a host hook", request.name()))
        }

        fn pdf_call(&mut self, name: &str, _args: &[PdfValue]) -> Result<PdfValue, String> {
            match name {
                "getcreationdate" => Ok(PdfValue::String(
                    prelum_expand::expand::PDFTEX_CREATION_DATE.as_bytes().to_vec(),
                )),
                _ => Err(format!("prelum-lua: pdf.{name} requires a host hook")),
            }
        }
    }
}

/// `\directlua`'s interpreter, when the build has one.
#[cfg(feature = "lua")]
struct LuaHook {
    lua: prelum_lua::Lua,
    host: std::rc::Rc<std::cell::RefCell<cli_lua_host::HostState>>,
    /// The machine facts a recorded run read, in the order it read them.
    replay: Vec<(String, Option<String>)>,
}

#[cfg(feature = "lua")]
impl LuaHook {
    fn new(
        inputs: &[std::path::PathBuf],
        replay: Vec<(String, Option<String>)>,
        ini: bool,
    ) -> LuaHook {
        let host = std::rc::Rc::new(std::cell::RefCell::new(cli_lua_host::HostState::default()));
        let mut lua = prelum_lua::Lua::with_roots_and_host(
            inputs,
            Box::new(cli_lua_host::CliLuaHost {
                state: std::rc::Rc::clone(&host),
            }),
        );
        if ini {
            lua.set_ini_version(true);
        }
        LuaHook { lua, host, replay }
    }
}

/// The `LUA READ` lines of a recorded run, as the reads they record.
///
/// The line is `LUA READ <name>=<value>`, or `LUA READ <name>` for a fact
/// whose value was absent.  The first `=` separates the two, so a name may
/// contain `:` (`os.getenv:HOME`) and a value may be anything after it.
#[cfg(feature = "lua")]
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
    fn prime(&self, input: &prelum_expand::LuaInput) {
        // A replay is the host's business: the engine says what it knows (the
        // token registers), and the host adds the recorded machine facts.
        let mut reads = input.reads.clone();
        reads.extend(self.replay.iter().cloned());
        self.lua.prime(&prelum_lua::Input {
            toks: input.toks.clone(),
            reads,
        });
    }

    fn prime_host(&self, snapshot: prelum_expand::LuaHostSnapshot) {
        *self.host.borrow_mut() = cli_lua_host::HostState::from_snapshot(snapshot);
    }

    fn take_host_changes(&self) -> prelum_expand::LuaHostChanges {
        let mut state = self.host.borrow_mut();
        std::mem::take(&mut state.changes)
    }

    fn run(&self, code: &[u8]) -> Result<prelum_expand::LuaOutput, String> {
        // A chunk is source text, and Lua's own scanner is UTF-8; the bytes
        // the document wrote are not, in general.
        let code = std::str::from_utf8(code)
            .map_err(|_| "the chunk is not valid UTF-8".to_string())?;
        let output = self.lua.run(code).map_err(|error| error.to_string())?;
        Ok(convert_lua_output(output))
    }

    fn run_with_scan(
        &self,
        code: &[u8],
        scanner: &mut dyn FnMut(
            &prelum_expand::LuaScanRequest,
        ) -> Result<prelum_expand::LuaScanValue, String>,
    ) -> Result<prelum_expand::LuaOutput, String> {
        let code = std::str::from_utf8(code)
            .map_err(|_| "the chunk is not valid UTF-8".to_string())?;
        let host = std::rc::Rc::clone(&self.host);
        let output = self
            .lua
            .run_with_scanner(code, &mut |request| {
                flush_pushed_tokens(&host, scanner)?;
                let request = map_lua_scan_request(request)?;
                let value = scanner(&request)?;
                map_lua_scan_value(value)
            })
            .map_err(|error| error.to_string())?;
        Ok(convert_lua_output(output))
    }

    fn run_function_with_scan(
        &self,
        id: i32,
        bytecode: bool,
        scanner: &mut dyn FnMut(
            &prelum_expand::LuaScanRequest,
        ) -> Result<prelum_expand::LuaScanValue, String>,
    ) -> Result<prelum_expand::LuaOutput, String> {
        let host = std::rc::Rc::clone(&self.host);
        let output = self
            .lua
            .run_function_with_scanner(id, bytecode, &mut |request| {
                flush_pushed_tokens(&host, scanner)?;
                let request = map_lua_scan_request(request)?;
                let value = scanner(&request)?;
                map_lua_scan_value(value)
            })
            .map_err(|error| error.to_string())?;
        Ok(convert_lua_output(output))
    }
}

#[cfg(feature = "lua")]
fn flush_pushed_tokens(
    host: &std::rc::Rc<std::cell::RefCell<cli_lua_host::HostState>>,
    scanner: &mut dyn FnMut(
        &prelum_expand::LuaScanRequest,
    ) -> Result<prelum_expand::LuaScanValue, String>,
) -> Result<(), String> {
    let batches = {
        let mut state = host.borrow_mut();
        if state.changes.pushed_tokens.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut state.changes.pushed_tokens)
        }
    };
    if !batches.is_empty() {
        scanner(&prelum_expand::LuaScanRequest::Insert(batches))?;
    }
    Ok(())
}

#[cfg(feature = "lua")]
fn convert_lua_output(output: prelum_lua::Output) -> prelum_expand::LuaOutput {
    let node_writes = output
        .node_ops
        .iter()
        .flat_map(|op| match op {
            prelum_lua::NodeOp::Write { nodes } => nodes
                .iter()
                .filter_map(|node| {
                    if node.node_type != 29 {
                        return None;
                    }
                    let font = match node.fields.get("font") {
                        Some(prelum_lua::NodeFieldValue::Int(value)) => {
                            u16::try_from(*value).ok()?
                        }
                        _ => return None,
                    };
                    let ch = match node.fields.get("char") {
                        Some(prelum_lua::NodeFieldValue::Int(value)) => {
                            u32::try_from(*value).ok()?
                        }
                        _ => return None,
                    };
                    Some(prelum_expand::LuaWrittenNode::Glyph { font, ch })
                })
                .collect::<Vec<_>>(),
        })
        .collect();
    prelum_expand::LuaOutput {
        node_writes,
        chunks: output
            .chunks
            .into_iter()
            .map(|chunk| prelum_expand::LuaChunk {
                text: chunk.text,
                other: chunk.other,
                catcode: chunk.catcode,
                catcode_table: chunk.catcode_table,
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
    }
}

#[cfg(feature = "lua")]
fn map_lua_scan_request(
    request: &prelum_lua::TokenScanRequest,
) -> Result<prelum_expand::LuaScanRequest, String> {
    use prelum_expand::LuaScanRequest as Out;
    use prelum_lua::TokenScanRequest as In;
    Ok(match request {
        In::Keyword {
            text,
            case_sensitive,
        } => Out::Keyword {
            text: text.clone(),
            case_sensitive: *case_sensitive,
        },
        In::Int => Out::Int,
        In::String => Out::String,
        In::Argument { expand } => Out::Argument { expand: *expand },
        In::Next => Out::Next,
        In::Token => Out::Token,
        In::Word => Out::Word,
        In::CsName => Out::CsName,
        other => {
            return Err(format!(
                "prelum-lua: {} requires a host hook",
                other.name()
            ))
        }
    })
}

#[cfg(feature = "lua")]
fn map_lua_scan_value(
    value: prelum_expand::LuaScanValue,
) -> Result<prelum_lua::TokenScanValue, String> {
    use prelum_expand::{LuaScanValue as In, LuaScannedToken};
    use prelum_lua::{TokenData, TokenScanValue as Out};
    Ok(match value {
        In::Nil => Out::Nil,
        In::Bool(flag) => Out::Bool(flag),
        In::Int(number) => Out::Int(number),
        In::String(bytes) => Out::String(bytes),
        In::Token(token) => Out::Token(match token {
            LuaScannedToken::Char { ch, cat } => TokenData {
                command: i32::from(cat),
                index: ch as i32,
                mode: ch as i32,
                csname: None,
                active: cat == 13,
                protected: false,
            },
            LuaScannedToken::Cs { name, meaning } => cli_lua_host::token_data(
                &name,
                cli_lua_host::HostToken { meaning },
            ),
            LuaScannedToken::Param(n) => TokenData {
                command: prelum_lua::token_command_id("mac_param").unwrap_or(133),
                index: i32::from(n),
                mode: i32::from(n),
                csname: None,
                active: false,
                protected: false,
            },
            LuaScannedToken::DontExpand => TokenData {
                command: prelum_lua::token_command_id("dont_expand").unwrap_or(133),
                index: 0,
                mode: 0,
                csname: None,
                active: false,
                protected: false,
            },
        }),
    })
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
         \x20   -T svg|dvi|xdv|pdf      what to write: the scene, the page list,\n\
         \x20                           or PDF (pdf needs --features pdf)\n\
         \x20   --personality pdftex|xetex|luatex  which engine to be (default pdftex)\n\
         \x20   --jobname NAME          the name of the output and the log\n\
         \x20   --output-directory DIR  where they go\n\
         \x20   --font-dir DIR          where NAME.tfm and NAME.pfb live\n\
         \x20   --input-dir DIR         where \\input and \\openin look first\n\
         \x20   --map-file FILE         which program a font name is drawn from\n\
         \x20   --encoding-dir DIR      where a map line's .enc files live\n\
         \x20   --outlines              draw each glyph as a path, embed no font\n\
         \x20   --pdf-compress=on|off  compress PDF streams (default on)\n\
         \x20   --no-compress-pdf       same as --pdf-compress=off\n\
         \x20   --pdf-version=1.4|1.7|2.0  PDF header version (default 1.7)\n\
         \x20   --pdf-title TEXT        PDF document title\n\
         \x20   --pdf-author TEXT       PDF document author\n\
         \x20   --pdf-subject TEXT      PDF document subject\n\
         \x20   --pdf-keywords TEXT     PDF document keywords\n\
         \x20   --pdf-creator TEXT      PDF document creator\n\
         \x20   --pdf-language TAG      PDF document language, e.g. en-US\n\
         \x20   --format FILE           load a dumped format first\n\
         \x20   --fixed-point N         rerun up to N passes until written files\n\
         \x20                           (.aux, .toc, ...) stop changing\n\
         \x20   --store-dir DIR         persistent content-addressed report cache\n\
         \x20                           for fixed-point runs\n\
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
