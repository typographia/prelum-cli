//! `prelum` — the command line.
//!
//! At this stage it only has a tokenizer, so it only has one useful verb:
//! `prelum tokens FILE`, which prints what L0 sees.  That is the tool used to
//! answer "what did TeX actually read here" while the engine grows.

use std::io::Write;
use std::process::ExitCode;

use prelum_input::{BytesSource, Catcode, CatcodeTable, Lexer, Token};

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else {
        usage();
        return ExitCode::from(2);
    };
    match cmd.as_str() {
        "tokens" => {
            let Some(path) = args.next() else {
                usage();
                return ExitCode::from(2);
            };
            match dump_tokens(&path) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("prelum: {path}: {e}");
                    ExitCode::from(3)
                }
            }
        }
        "-h" | "--help" | "help" => {
            usage();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("prelum: unknown command '{other}'");
            usage();
            ExitCode::from(2)
        }
    }
}

fn usage() {
    eprintln!(
        "prelum 0.0.1 — a pure-Rust TeX engine\n\
         \n\
         USAGE:\n\
         \x20   prelum tokens FILE     print the token stream of FILE\n\
         \x20   prelum help            this message"
    );
}

fn dump_tokens(path: &str) -> std::io::Result<()> {
    let source = BytesSource::from_path(path)?;
    let mut lexer = Lexer::new(CatcodeTable::plain());
    lexer.push(Box::new(source));

    let out = std::io::stdout();
    let mut out = out.lock();

    while let Some(token) = lexer.next_token() {
        let span = lexer.span();
        let text = match token {
            Token::Char(c, cat) => format!("char {:?} ({})", c as char, cat_name(cat)),
            Token::Cs(cs) => format!(
                "cs   \\{}",
                String::from_utf8_lossy(lexer.interner().name(cs))
            ),
            Token::Param(n) => format!("param #{n}"),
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
