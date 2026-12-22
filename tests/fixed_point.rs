//! The opt-in fixed-point mode: passes, diagnostics and deterministic outputs.
//!
//! These run the binary because the contract is the CLI: pass counts on
//! stderr, files in the output directory, and exit codes.  No fonts are used.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "prelum-fixed-point-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn prelum(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_prelum"))
        .args(args)
        .output()
        .expect("the binary runs")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn run_fixed(dir: &Path, tex: &Path, extra: &[&str], budget: &str) -> Output {
    let mut args = vec![
        tex.to_str().expect("a path"),
        "--fixed-point",
        budget,
        "--output-directory",
        dir.to_str().expect("a path"),
    ];
    args.extend_from_slice(extra);
    prelum(&args)
}

fn run_plain(dir: &Path, tex: &Path, extra: &[&str]) -> Output {
    let mut args = vec![
        tex.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ];
    args.extend_from_slice(extra);
    prelum(&args)
}

/// A document that reads its `.aux`, increments until 3, then writes 3 again.
const INCREMENTING_AUX: &str = r#"\count0=0
\openin0=doc.aux
\ifeof0 \else \read0 to\line \count0=\line \fi
\closein0
\ifnum\count0<3 \advance\count0 by 1 \fi
\immediate\openout0=doc.aux
\immediate\write0{\the\count0}
\closeout0
\shipout\vbox{\hrule width 10pt}
\end
"#;

/// A document that increments without a bound: never settles.
const RUNNING_AUX: &str = r#"\count0=0
\openin0=doc.aux
\ifeof0 \else \read0 to\line \count0=\line \fi
\closein0
\advance\count0 by 1
\immediate\openout0=doc.aux
\immediate\write0{\the\count0}
\closeout0
\shipout\vbox{\hrule width 10pt}
\end
"#;

/// A document whose `.aux` toggles 1, 2, 1, 2: the memo sees a repeated
/// input state before the budget runs out.
const OSCILLATING_AUX: &str = r#"\count0=0
\openin0=doc.aux
\ifeof0
  \count0=1
\else
  \read0 to\line \count0=\line
  \ifnum\count0=1 \count0=2 \else \count0=1 \fi
\fi
\closein0
\immediate\openout0=doc.aux
\immediate\write0{\the\count0}
\closeout0
\shipout\vbox{\hrule width 10pt}
\end
"#;

const NO_AUX: &str = r"\shipout\vbox{\hrule width 10pt}\end";

#[test]
fn fixed_point_reaches_stability_and_matches_a_settled_single_pass() {
    let dir = scratch("stable");
    let tex = dir.join("doc.tex");
    std::fs::write(&tex, INCREMENTING_AUX).expect("the document is written");

    let run = run_fixed(&dir, &tex, &[], "8");
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    assert!(
        stderr(&run).contains("fixed point reached after 4 passes"),
        "{}",
        stderr(&run)
    );
    assert_eq!(
        std::fs::read(dir.join("doc.aux")).expect("the aux is there"),
        b"3\n"
    );
    let cold_svg = std::fs::read(dir.join("doc.svg")).expect("the SVG is there");
    let cold_log = std::fs::read(dir.join("doc.log")).expect("the log is there");

    // A warm run starts from the on-disk aux: one pass confirms it, and the
    // output and log are the settled bytes, not a new picture.
    let warm = run_fixed(&dir, &tex, &[], "8");
    assert_eq!(warm.status.code(), Some(0), "{}", stderr(&warm));
    assert!(
        stderr(&warm).contains("fixed point reached after 1 pass"),
        "{}",
        stderr(&warm)
    );
    assert_eq!(
        std::fs::read(dir.join("doc.svg")).expect("the SVG is there"),
        cold_svg
    );
    assert_eq!(
        std::fs::read(dir.join("doc.log")).expect("the log is there"),
        cold_log
    );
    assert_eq!(
        std::fs::read(dir.join("doc.aux")).expect("the aux is there"),
        b"3\n"
    );

    // Default mode is one pass and writes exactly what the settled pass of
    // the fixed-point run wrote.
    let single = run_plain(&dir, &tex, &[]);
    assert_eq!(single.status.code(), Some(0), "{}", stderr(&single));
    assert!(
        !stderr(&single).contains("fixed point"),
        "{}",
        stderr(&single)
    );
    assert_eq!(
        std::fs::read(dir.join("doc.svg")).expect("the SVG is there"),
        cold_svg
    );
    assert_eq!(
        std::fs::read(dir.join("doc.log")).expect("the log is there"),
        cold_log
    );
    assert_eq!(
        std::fs::read(dir.join("doc.aux")).expect("the aux is there"),
        b"3\n"
    );
}

#[test]
fn default_mode_is_single_pass_with_one_aux_write() {
    let dir = scratch("default-one-pass");
    let tex = dir.join("doc.tex");
    std::fs::write(&tex, INCREMENTING_AUX).expect("the document is written");

    let run = run_plain(&dir, &tex, &[]);
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    assert!(stderr(&run).is_empty(), "{}", stderr(&run));
    assert_eq!(
        std::fs::read(dir.join("doc.aux")).expect("the aux is there"),
        b"1\n"
    );
    assert!(dir.join("doc.svg").exists());
    assert!(dir.join("doc.log").exists());
}

#[test]
fn an_exhausted_budget_is_a_nonzero_diagnostic_and_keeps_the_last_state() {
    let dir = scratch("unsettled");
    let tex = dir.join("doc.tex");
    std::fs::write(&tex, RUNNING_AUX).expect("the document is written");

    let run = run_fixed(&dir, &tex, &[], "3");
    assert_eq!(run.status.code(), Some(1), "{}", stderr(&run));
    let message = stderr(&run);
    assert!(
        message.contains("fixed point not reached after 3 passes"),
        "{message}"
    );
    assert!(message.contains("budget 3"), "{message}");
    assert_eq!(
        std::fs::read(dir.join("doc.aux")).expect("the aux is there"),
        b"3\n"
    );
    assert!(dir.join("doc.svg").exists());
    assert!(dir.join("doc.log").exists());
}

#[test]
fn a_memo_hit_still_leaves_the_logical_last_pass_state_on_disk() {
    let dir = scratch("memo-cycle");
    let tex = dir.join("doc.tex");
    std::fs::write(&tex, OSCILLATING_AUX).expect("the document is written");

    // Pass 4 replays the input state of pass 2 from the memo; the returned
    // state is still pass 4's output, which must be what the directory holds.
    let run = run_fixed(&dir, &tex, &[], "4");
    assert_eq!(run.status.code(), Some(1), "{}", stderr(&run));
    assert!(
        stderr(&run).contains("fixed point not reached after 4 passes"),
        "{}",
        stderr(&run)
    );
    assert_eq!(
        std::fs::read(dir.join("doc.aux")).expect("the aux is there"),
        b"2\n"
    );
}

#[test]
fn no_auxiliary_files_settle_after_one_pass() {
    let dir = scratch("no-aux");
    let tex = dir.join("doc.tex");
    std::fs::write(&tex, NO_AUX).expect("the document is written");

    let run = run_fixed(&dir, &tex, &[], "5");
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    assert!(
        stderr(&run).contains("fixed point reached after 1 pass"),
        "{}",
        stderr(&run)
    );
    assert!(dir.join("doc.svg").exists());
    assert!(dir.join("doc.log").exists());
    assert!(!dir.join("doc.aux").exists());
}

#[test]
fn toc_bbl_and_idx_reports_all_enter_the_fixed_point_state() {
    let dir = scratch("report-files");
    let tex = dir.join("doc.tex");
    std::fs::write(
        &tex,
        r#"\count0=0
\openin0=doc.toc
\ifeof0 \else \read0 to\line \count0=\line \fi
\closein0
\ifnum\count0<2 \advance\count0 by 1 \fi
\immediate\openout0=doc.toc
\immediate\write0{\the\count0}
\closeout0
\immediate\openout1=refs.bbl
\immediate\write1{bbl \the\count0}
\closeout1
\immediate\openout2=the.idx
\immediate\write2{idx \the\count0}
\closeout2
\shipout\vbox{\hrule width 10pt}
\end
"#,
    )
    .expect("the document is written");

    let run = prelum(&[
        tex.to_str().expect("a path"),
        "--fixed-point=8",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    assert!(
        stderr(&run).contains("fixed point reached after 3 passes"),
        "{}",
        stderr(&run)
    );
    assert_eq!(
        std::fs::read(dir.join("doc.toc")).expect("the toc is there"),
        b"2\n"
    );
    assert_eq!(
        std::fs::read(dir.join("refs.bbl")).expect("the bbl is there"),
        b"bbl 2\n"
    );
    assert_eq!(
        std::fs::read(dir.join("the.idx")).expect("the idx is there"),
        b"idx 2\n"
    );
}

#[test]
fn missing_source_and_invalid_budgets_fail_before_any_pass() {
    let dir = scratch("errors");
    let missing = dir.join("missing.tex");
    let run = run_fixed(&dir, &missing, &[], "3");
    assert_eq!(run.status.code(), Some(3), "{}", stderr(&run));
    assert!(
        !stderr(&run).contains("fixed point"),
        "the pass loop must not start: {}",
        stderr(&run)
    );
    assert!(!dir.join("missing.svg").exists());

    for budget in ["0", "nope"] {
        let out = prelum(&[
            missing.to_str().expect("a path"),
            "--fixed-point",
            budget,
            "--output-directory",
            dir.to_str().expect("a path"),
        ]);
        assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
        assert!(stderr(&out).contains("--fixed-point"), "{}", stderr(&out));
    }

    let no_input = prelum(&["--fixed-point", "3"]);
    assert_eq!(no_input.status.code(), Some(2), "{}", stderr(&no_input));
}

#[test]
fn stdin_is_buffered_once_and_works_across_passes() {
    let dir = scratch("stdin");
    let mut child = Command::new(env!("CARGO_BIN_EXE_prelum"))
        .args([
            "-",
            "--fixed-point",
            "8",
            "--jobname",
            "doc",
            "--output-directory",
            dir.to_str().expect("a path"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary starts");
    child
        .stdin
        .as_mut()
        .expect("stdin is piped")
        .write_all(INCREMENTING_AUX.as_bytes())
        .expect("the source is piped");
    let run = child.wait_with_output().expect("the binary finishes");
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    assert!(
        stderr(&run).contains("fixed point reached after 4 passes"),
        "{}",
        stderr(&run)
    );
    assert_eq!(
        std::fs::read(dir.join("doc.aux")).expect("the aux is there"),
        b"3\n"
    );
    assert!(dir.join("doc.svg").exists());
    assert!(dir.join("doc.log").exists());
}

#[test]
fn output_directory_same_as_input_leaves_the_source_alone() {
    let dir = scratch("same-dir");
    let tex = dir.join("doc.tex");
    std::fs::write(&tex, INCREMENTING_AUX).expect("the document is written");

    let run = run_fixed(&dir, &tex, &[], "8");
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    assert!(
        stderr(&run).contains("fixed point reached after 4 passes"),
        "{}",
        stderr(&run)
    );
    assert_eq!(
        std::fs::read_to_string(&tex).expect("the source is still there"),
        INCREMENTING_AUX
    );
    assert_eq!(
        std::fs::read(dir.join("doc.aux")).expect("the aux is there"),
        b"3\n"
    );
}

#[test]
fn ini_dump_with_fixed_point_writes_one_identical_format() {
    let dir = scratch("ini-dump");
    let tex = dir.join("dumped.tex");
    std::fs::write(&tex, "\\dump\n").expect("the driver is written");

    let default = prelum(&[
        "-ini",
        tex.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(default.status.code(), Some(0), "{}", stderr(&default));
    let default_fmt = std::fs::read(dir.join("dumped.fmt")).expect("the default format");
    let default_log = std::fs::read(dir.join("dumped.log")).expect("the default log");

    let fixed = prelum(&[
        "-ini",
        "--fixed-point",
        "3",
        tex.to_str().expect("a path"),
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(fixed.status.code(), Some(0), "{}", stderr(&fixed));
    assert!(stderr(&fixed).contains("stopped after 1 pass"), "{}", stderr(&fixed));

    assert_eq!(
        std::fs::read(dir.join("dumped.fmt")).expect("the fixed format"),
        default_fmt
    );
    assert_eq!(
        std::fs::read(dir.join("dumped.log")).expect("the fixed log"),
        default_log
    );
}

#[test]
fn a_dumped_format_loads_fresh_for_every_fixed_point_pass() {
    let dir = scratch("format-passes");
    let driver = dir.join("tiny.tex");
    std::fs::write(
        &driver,
        "\\catcode123=1 \\catcode125=2 \\catcode61=12 \\catcode35=6\n\\dump\n",
    )
    .expect("the format driver is written");
    let build = prelum(&[
        "-ini",
        driver.to_str().expect("a path"),
        "--jobname",
        "tiny",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(build.status.code(), Some(0), "{}", stderr(&build));
    let format = dir.join("tiny.fmt");
    assert!(format.exists(), "the format was written");

    let tex = dir.join("doc.tex");
    std::fs::write(&tex, INCREMENTING_AUX).expect("the document is written");
    let run = prelum(&[
        tex.to_str().expect("a path"),
        "--format",
        format.to_str().expect("a path"),
        "--fixed-point",
        "8",
        "--jobname",
        "doc",
        "--output-directory",
        dir.to_str().expect("a path"),
    ]);
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    assert!(
        stderr(&run).contains("fixed point reached after 4 passes"),
        "{}",
        stderr(&run)
    );
    assert_eq!(
        std::fs::read(dir.join("doc.aux")).expect("the aux is there"),
        b"3\n"
    );
}
