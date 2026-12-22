use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

const BASE_DATE: &str = "1700000000";
const BASE_MACHINE: &str = "linux-x86_64";

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "prelum-store-cache-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn run_fixed(
    out_dir: &Path,
    tex: &Path,
    store: Option<&Path>,
    extra: &[&str],
    envs: &[(&str, &str)],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_prelum"));
    command
        .arg(tex)
        .args(["--fixed-point", "8", "--output-directory"])
        .arg(out_dir);
    if let Some(store) = store {
        command.arg("--store-dir").arg(store);
    }
    command.args(extra);
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("the binary runs")
}

fn entry_inode(path: &Path) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).expect("metadata").ino()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        0
    }
}

#[derive(Debug, PartialEq, Eq)]
struct StoreEntry {
    name: String,
    bytes: Vec<u8>,
    inode: u64,
}

fn snapshot_store(dir: &Path) -> Vec<StoreEntry> {
    let mut entries: Vec<StoreEntry> = std::fs::read_dir(dir)
        .expect("store directory")
        .map(|entry| {
            let entry = entry.expect("store entry");
            let path = entry.path();
            let name = entry
                .file_name()
                .into_string()
                .expect("utf-8 store entry name");
            assert!(
                name.starts_with("keyed-") && !name.contains(".tmp-"),
                "unexpected store file {name}"
            );
            StoreEntry {
                bytes: std::fs::read(&path).expect("store entry bytes"),
                inode: entry_inode(&path),
                name,
            }
        })
        .collect();
    entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    entries
}

fn snapshot_files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .expect("output directory")
        .map(|entry| {
            let entry = entry.expect("output entry");
            let name = entry
                .file_name()
                .into_string()
                .expect("utf-8 output name");
            (name, std::fs::read(entry.path()).expect("output bytes"))
        })
        .collect();
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    files
}

#[test]
fn unchanged_cross_process_build_reuses_store_and_writes_identical_bytes() {
    let base = scratch("reuse");
    let tex = base.join("doc.tex");
    std::fs::write(&tex, INCREMENTING_AUX).expect("the document is written");
    let out1 = base.join("out1");
    let out2 = base.join("out2");
    let out3 = base.join("out3");
    let store = base.join("store");
    let envs = [
        ("SOURCE_DATE_EPOCH", BASE_DATE),
        ("PRELUM_MACHINE", BASE_MACHINE),
    ];

    let first = run_fixed(&out1, &tex, Some(&store), &[], &envs);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    assert!(
        stderr(&first).contains("fixed point reached after 4 passes"),
        "{}",
        stderr(&first)
    );
    let cold_store = snapshot_store(&store);
    assert_eq!(cold_store.len(), 1);
    let outputs1 = snapshot_files(&out1);
    assert!(
        outputs1
            .iter()
            .any(|(name, bytes)| name == "doc.aux" && bytes == b"3\n"),
        "{outputs1:?}"
    );

    let second = run_fixed(&out2, &tex, Some(&store), &[], &envs);
    assert_eq!(second.status.code(), Some(0), "{}", stderr(&second));
    assert!(
        stderr(&second).contains("fixed point reached after 1 pass"),
        "{}",
        stderr(&second)
    );
    assert_eq!(
        snapshot_store(&store),
        cold_store,
        "the warm run must read the stored report artifact without rewriting it"
    );
    assert_eq!(
        snapshot_files(&out2),
        outputs1,
        "the warm run writes byte-identical outputs"
    );

    let cold = run_fixed(&out3, &tex, None, &[], &envs);
    assert_eq!(cold.status.code(), Some(0), "{}", stderr(&cold));
    assert!(
        stderr(&cold).contains("fixed point reached after 4 passes"),
        "{}",
        stderr(&cold)
    );
    assert_eq!(snapshot_files(&out3), outputs1);
}

#[test]
fn changed_key_inputs_miss_and_write_separate_store_entries() {
    let base = scratch("invalidate");
    let tex = base.join("doc.tex");
    std::fs::write(&tex, INCREMENTING_AUX).expect("the document is written");
    let store = base.join("store");
    let base_envs = [
        ("SOURCE_DATE_EPOCH", BASE_DATE),
        ("PRELUM_MACHINE", BASE_MACHINE),
    ];
    let base_out = base.join("out-base");
    let initial = run_fixed(&base_out, &tex, Some(&store), &[], &base_envs);
    assert_eq!(initial.status.code(), Some(0), "{}", stderr(&initial));
    assert!(
        stderr(&initial).contains("fixed point reached after 4 passes"),
        "{}",
        stderr(&initial)
    );
    let initial_store = snapshot_store(&store);
    assert_eq!(initial_store.len(), 1);
    let base_entry = &initial_store[0];

    struct Variant {
        name: &'static str,
        extra: Vec<&'static str>,
        envs: Vec<(&'static str, &'static str)>,
    }
    let variants = [
        Variant {
            name: "personality",
            extra: vec!["--personality", "xetex"],
            envs: base_envs.to_vec(),
        },
        Variant {
            name: "options",
            extra: vec!["-T", "dvi"],
            envs: base_envs.to_vec(),
        },
        Variant {
            name: "date",
            extra: Vec::new(),
            envs: vec![
                ("SOURCE_DATE_EPOCH", "1700000001"),
                ("PRELUM_MACHINE", BASE_MACHINE),
            ],
        },
        Variant {
            name: "machine",
            extra: Vec::new(),
            envs: vec![
                ("SOURCE_DATE_EPOCH", BASE_DATE),
                ("PRELUM_MACHINE", "darwin-arm64"),
            ],
        },
    ];
    let mut expected_entries = 1;
    for Variant {
        name,
        extra,
        envs,
    } in variants
    {
        let out = base.join(format!("out-{name}"));
        let cold = run_fixed(&out, &tex, Some(&store), &extra, &envs);
        assert_eq!(cold.status.code(), Some(0), "{name}: {}", stderr(&cold));
        assert!(
            stderr(&cold).contains("fixed point reached after 4 passes"),
            "{name}: a changed key must miss the store: {}",
            stderr(&cold)
        );
        expected_entries += 1;
        let snapshot = snapshot_store(&store);
        assert_eq!(snapshot.len(), expected_entries, "{name}: {snapshot:?}");
        assert!(
            snapshot.contains(base_entry),
            "{name}: the base artifact entry must survive unchanged"
        );
        let cold_outputs = snapshot_files(&out);

        let out2 = base.join(format!("out-{name}-warm"));
        let warm = run_fixed(&out2, &tex, Some(&store), &extra, &envs);
        assert_eq!(warm.status.code(), Some(0), "{name}: {}", stderr(&warm));
        assert!(
            stderr(&warm).contains("fixed point reached after 1 pass"),
            "{name}: the variant key must now hit: {}",
            stderr(&warm)
        );
        assert_eq!(
            snapshot_store(&store),
            snapshot,
            "{name}: the variant warm hit must not rewrite the store"
        );
        assert_eq!(snapshot_files(&out2), cold_outputs, "{name}");
    }
}

#[test]
fn corrupt_store_artifact_falls_back_cold_and_is_repaired() {
    let base = scratch("corrupt");
    let tex = base.join("doc.tex");
    std::fs::write(&tex, INCREMENTING_AUX).expect("the document is written");
    let out1 = base.join("out1");
    let out2 = base.join("out2");
    let store = base.join("store");
    let envs = [
        ("SOURCE_DATE_EPOCH", BASE_DATE),
        ("PRELUM_MACHINE", BASE_MACHINE),
    ];

    let first = run_fixed(&out1, &tex, Some(&store), &[], &envs);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let snapshot = snapshot_store(&store);
    assert_eq!(snapshot.len(), 1);
    let entry_path = store.join(&snapshot[0].name);
    std::fs::write(&entry_path, b"corrupt report artifact").expect("corrupt the entry");

    let repaired = run_fixed(&out2, &tex, Some(&store), &[], &envs);
    assert_eq!(repaired.status.code(), Some(0), "{}", stderr(&repaired));
    assert!(
        stderr(&repaired).contains("fixed point reached after 4 passes"),
        "{}",
        stderr(&repaired)
    );
    let after = snapshot_store(&store);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].name, snapshot[0].name);
    assert_eq!(after[0].bytes, snapshot[0].bytes);
    assert_eq!(snapshot_files(&out2), snapshot_files(&out1));
}
