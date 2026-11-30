//! 用仓库的评测集度量一个 librime 方案：逐条键入、读候选、与期望文本对照。
//!
//! ```text
//! cargo run --release -p shurufa-rime-core --example eval -- \
//!     --set resources/eval/quanpin-words-v1.tsv --set resources/eval/sentences-v1.tsv --out target/rime-eval
//! ```
//!
//! 每次运行都从 `target/rime/template` 克隆一份全新的用户目录，只键入、不上屏，所以不产生学习；
//! 每条用例键入两遍，报告两遍首选不一致的条数。评测集每行是 `id<TAB>输入<TAB>期望<TAB>音节数`。
//!
//! 也用来核对装进 app bundle 的载荷（`platforms/macos/build-shurufa.sh`）：`--library`、`--shared` 指向
//! 包里的 librime 与只读数据，`--empty-user` 从空的用户目录起步，`--grammar` 把语法模型链接进用户目录，
//! `--require-top1` 在任何一条的首选不是期望文本时以非零退出。

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use shurufa_rime_core::{Directories, Rime, Session};

/// 对照期望文本时读的候选条数；命中名次超出它记为未命中。
const DEPTH: usize = 10;

struct Arguments {
    library: PathBuf,
    shared: PathBuf,
    /// 克隆成用户目录的模板；`None` 时从空目录起步。
    template: Option<PathBuf>,
    grammar: Option<PathBuf>,
    schema: String,
    sets: Vec<PathBuf>,
    out: Option<PathBuf>,
    require_top1: bool,
}

fn arguments() -> Result<Arguments, String> {
    let mut root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/rime");
    let (mut library, mut shared, mut template) = (None, None, None);
    let mut parsed = Arguments {
        library: PathBuf::new(),
        shared: PathBuf::new(),
        template: None,
        grammar: None,
        schema: "shurufa".to_owned(),
        sets: Vec::new(),
        out: None,
        require_top1: false,
    };
    let mut empty_user = false;
    let mut words = std::env::args().skip(1);
    while let Some(flag) = words.next() {
        match flag.as_str() {
            "--empty-user" => empty_user = true,
            "--require-top1" => parsed.require_top1 = true,
            _ => {
                let value = words
                    .next()
                    .ok_or_else(|| format!("{flag} needs a value"))?;
                match flag.as_str() {
                    "--root" => root = PathBuf::from(value),
                    "--library" => library = Some(PathBuf::from(value)),
                    "--shared" => shared = Some(PathBuf::from(value)),
                    "--template" => template = Some(PathBuf::from(value)),
                    "--grammar" => parsed.grammar = Some(PathBuf::from(value)),
                    "--schema" => parsed.schema = value,
                    "--set" => parsed.sets.push(PathBuf::from(value)),
                    "--out" => parsed.out = Some(PathBuf::from(value)),
                    _ => return Err(format!("unknown argument {flag}")),
                }
            }
        }
    }
    if parsed.sets.is_empty() {
        return Err("at least one --set is required".to_owned());
    }
    parsed.library = library.unwrap_or_else(|| root.join("librime/dist/lib/librime.1.dylib"));
    parsed.shared = shared.unwrap_or_else(|| root.join("shared"));
    parsed.template = (!empty_user).then(|| template.unwrap_or_else(|| root.join("template")));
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
    match arguments.template.as_ref() {
        Some(template) => {
            // APFS 克隆，瞬间完成且不占额外空间。
            let cloned = std::process::Command::new("cp")
                .args(["-c", "-R"])
                .arg(template)
                .arg(&target)
                .status()
                .map_err(|error| error.to_string())?;
            if !cloned.success() {
                return Err(format!(
                    "cannot clone {}; run scripts/prepare_rime.py first",
                    template.display()
                ));
            }
        }
        None => std::fs::create_dir(&target).map_err(|error| error.to_string())?,
    }
    if let Some(grammar) = arguments.grammar.as_ref() {
        let name = grammar.file_name().ok_or("--grammar needs a file path")?;
        std::os::unix::fs::symlink(grammar, target.join(name))
            .map_err(|error| format!("cannot link {}: {error}", grammar.display()))?;
    }
    let log = user.path().join("log");
    std::fs::create_dir(&log).map_err(|error| error.to_string())?;
    let rime = Rime::start(&Directories {
        library: arguments.library.clone(),
        shared_data: arguments.shared.clone(),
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
        if arguments.require_top1 && top1 != total {
            return Err(format!(
                "{name}: {} of {total} cases do not have the expected text first",
                total - top1
            ));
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
