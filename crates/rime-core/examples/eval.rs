//! 用仓库的评测集度量一个 librime 方案：逐条键入、读候选、与期望文本对照。
//!
//! ```text
//! cargo run --release -p shurufa-rime-core --example eval -- \
//!     --set resources/eval/quanpin-words-v1.tsv --set resources/eval/sentences-v1.tsv --out target/rime-eval
//! ```
//!
//! 每次运行都从 `target/rime/template` 克隆一份全新的用户目录，只键入、不上屏，所以不产生学习；
//! 每条用例键入两遍，报告两遍首选不一致的条数。评测集每行是 `id<TAB>输入<TAB>期望<TAB>音节数`。

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use shurufa_rime_core::{Directories, Rime, Session};

/// 对照期望文本时读的候选条数；命中名次超出它记为未命中。
const DEPTH: usize = 10;

struct Arguments {
    root: PathBuf,
    schema: String,
    sets: Vec<PathBuf>,
    out: Option<PathBuf>,
}

fn arguments() -> Result<Arguments, String> {
    let mut parsed = Arguments {
        root: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/rime"),
        schema: "shurufa".to_owned(),
        sets: Vec::new(),
        out: None,
    };
    let mut words = std::env::args().skip(1);
    while let Some(flag) = words.next() {
        let value = words
            .next()
            .ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--root" => parsed.root = PathBuf::from(value),
            "--schema" => parsed.schema = value,
            "--set" => parsed.sets.push(PathBuf::from(value)),
            "--out" => parsed.out = Some(PathBuf::from(value)),
            _ => return Err(format!("unknown argument {flag}")),
        }
    }
    if parsed.sets.is_empty() {
        return Err("at least one --set is required".to_owned());
    }
    Ok(parsed)
}

fn candidates(session: &Session, input: &str) -> Vec<String> {
    session.clear();
    for byte in input.bytes() {
        session.process_key(u32::from(byte), 0);
    }
    let texts = session
        .candidates(0, DEPTH)
        .into_iter()
        .map(|candidate| candidate.text)
        .collect();
    session.clear();
    texts
}

fn main() -> Result<(), String> {
    let arguments = arguments()?;
    let user = tempfile::tempdir().map_err(|error| error.to_string())?;
    let target = user.path().join("user");
    let cloned = std::process::Command::new("cp")
        .args(["-c", "-R"])
        .arg(arguments.root.join("template"))
        .arg(&target)
        .status()
        .map_err(|error| error.to_string())?;
    if !cloned.success() {
        return Err("cannot clone target/rime/template; run scripts/prepare_rime.py first".into());
    }
    let log = user.path().join("log");
    std::fs::create_dir(&log).map_err(|error| error.to_string())?;
    let rime = Rime::start(&Directories {
        library: arguments.root.join("librime/dist/lib/librime.1.dylib"),
        shared_data: arguments.root.join("shared"),
        user_data: target,
        log,
    })
    .map_err(|error| error.to_string())?;
    let session = rime
        .create_session(&arguments.schema)
        .map_err(|error| error.to_string())?;
    if let Some(out) = arguments.out.as_ref() {
        std::fs::create_dir_all(out).map_err(|error| error.to_string())?;
    }
    for set in &arguments.sets {
        let name = set
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or("set path has no file name")?;
        let text =
            std::fs::read_to_string(set).map_err(|error| format!("{}: {error}", set.display()))?;
        let (mut total, mut top1, mut top5, mut found, mut unstable) =
            (0usize, 0usize, 0usize, 0usize, 0usize);
        let mut rows = String::new();
        let started = Instant::now();
        for line in text.lines() {
            if line.is_empty() || line.starts_with('#') || line.starts_with("id\t") {
                continue;
            }
            let mut fields = line.split('\t');
            let (Some(id), Some(input), Some(gold)) = (fields.next(), fields.next(), fields.next())
            else {
                return Err(format!("{}: malformed line: {line}", set.display()));
            };
            let first = candidates(&session, input);
            let second = candidates(&session, input);
            unstable += usize::from(first.first() != second.first());
            let rank = first
                .iter()
                .position(|text| text == gold)
                .map(|index| index + 1);
            total += 1;
            top1 += usize::from(rank == Some(1));
            top5 += usize::from(rank.is_some_and(|rank| rank <= 5));
            found += usize::from(rank.is_some());
            let row = serde_json::json!({
                "id": id, "input": input, "gold": gold, "rank": rank,
                "candidates": first.iter().take(6).collect::<Vec<_>>(),
            });
            writeln!(rows, "{row}").map_err(|error| error.to_string())?;
        }
        if total == 0 {
            return Err(format!("{}: no cases", set.display()));
        }
        if let Some(out) = arguments.out.as_ref() {
            let path = out.join(format!("{}-{name}.jsonl", arguments.schema));
            std::fs::write(&path, rows).map_err(|error| format!("{}: {error}", path.display()))?;
        }
        let rate = |count: usize| (count as f64 / total as f64 * 1000.0).round() / 1000.0;
        println!(
            "{}",
            serde_json::json!({
                "schema": arguments.schema, "set": name, "n": total,
                "top1": rate(top1), "top5": rate(top5), "found": rate(found),
                "repeat_mismatch": unstable,
                "ms_per_case": (started.elapsed().as_secs_f64() * 500.0 / total as f64 * 100.0).round() / 100.0,
            })
        );
    }
    Ok(())
}
