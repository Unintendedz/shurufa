//! 在真实 librime 与固定版本的万象方案上核对会话契约。
//!
//! 需要先运行 `scripts/prepare_rime.py` 准备 `target/rime/`；没有准备时每条测试打印 `skipped:` 后通过。
//! librime 是进程级单例，所以整个测试进程共用一份从模板克隆出来的用户目录，测试之间串行，
//! 并且各自使用互不相同的输入，学习不会串到别的测试里。输入取自公开评测集，不含真实用户数据。

use super::*;
use std::sync::{Mutex, MutexGuard, OnceLock};

struct Fixture {
    rime: Arc<Rime>,
    _user: tempfile::TempDir,
}

static FIXTURE: OnceLock<Option<Fixture>> = OnceLock::new();
static SERIAL: Mutex<()> = Mutex::new(());

fn root() -> PathBuf {
    std::env::var_os("SHURUFA_RIME_ROOT").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/rime"),
        PathBuf::from,
    )
}

fn fixture() -> Option<(&'static Arc<Rime>, MutexGuard<'static, ()>)> {
    let guard = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = FIXTURE.get_or_init(|| {
        let root = root();
        if !root.join(".ready").is_file() {
            return None;
        }
        let user = tempfile::tempdir().ok()?;
        let target = user.path().join("user");
        // APFS 克隆，瞬间完成且不占额外空间。
        let cloned = std::process::Command::new("cp")
            .args(["-c", "-R"])
            .arg(root.join("wanxiang-template"))
            .arg(&target)
            .status()
            .ok()?;
        if !cloned.success() {
            return None;
        }
        let log = user.path().join("log");
        std::fs::create_dir(&log).ok()?;
        let rime = Rime::start(&Directories {
            library: root.join("librime/dist/lib/librime.1.dylib"),
            shared_data: root.join("shared"),
            user_data: target,
            log,
        })
        .ok()?;
        Some(Fixture { rime, _user: user })
    });
    match fixture {
        Some(fixture) => Some((&fixture.rime, guard)),
        None => {
            eprintln!("skipped: run scripts/prepare_rime.py to prepare target/rime");
            None
        }
    }
}

fn typed(rime: &Arc<Rime>, input: &str) -> Session {
    let session = rime.create_session("wanxiang").expect("session");
    for byte in input.bytes() {
        assert!(
            session.process_key(u32::from(byte), 0),
            "{input}: key not handled"
        );
    }
    session
}

fn texts(context: &Context) -> Vec<&str> {
    context
        .candidates
        .iter()
        .map(|candidate| candidate.text.as_str())
        .collect()
}

/// 同一串输入在两个全新会话里给出完全相同的候选页；固定版本的方案对这些词的首选也是已知的。
#[test]
fn default_candidates_are_deterministic() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    assert!(rime.version().starts_with("1.17"), "{}", rime.version());
    for (input, expected) in [("yexiao", "夜宵"), ("juni", "拘泥"), ("jueyu", "绝育")] {
        let first = typed(rime, input).context();
        let second = typed(rime, input).context();
        assert_eq!(first, second, "{input}");
        assert_eq!(texts(&first).first().copied(), Some(expected), "{input}");
        assert_eq!(first.highlighted, 0);
    }
}

/// 空格上屏的就是此刻高亮的那一条，上屏后组字结束。
#[test]
fn space_commits_the_highlighted_candidate() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let session = typed(rime, "wocang");
    let status = session.status();
    assert!(status.is_composing);
    assert_eq!(status.schema_id, "wanxiang");
    let shown = session.context();
    let highlighted = shown.candidates[shown.highlighted].text.clone();
    assert_eq!(shown.commit_preview, highlighted);
    assert!(session.process_key(keys::SPACE, 0));
    assert_eq!(session.take_commit().as_deref(), Some(highlighted.as_str()));
    assert_eq!(session.take_commit(), None);
    assert!(session.context().preedit.is_empty());
    assert!(!session.status().is_composing);
}

/// 明确改选：上屏的是选中的那一条，之后重输时它排在默认位置。
#[test]
fn explicit_selection_is_committed_and_learned() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let session = typed(rime, "changnian");
    let shown = session.context();
    let (default, chosen) = (
        shown.candidates[0].text.clone(),
        shown.candidates[1].text.clone(),
    );
    assert_eq!(chosen.chars().count(), default.chars().count(), "{shown:?}");
    assert!(session.select_on_page(1));
    assert_eq!(session.take_commit().as_deref(), Some(chosen.as_str()));
    drop(session);
    let again = typed(rime, "changnian").context();
    assert_eq!(again.candidates[0].text, chosen, "{again:?}");
}

/// 默认接受不改变之后的默认候选。
#[test]
fn accepting_the_default_keeps_the_default() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let session = typed(rime, "huipiao");
    let default = session.context().candidates[0].text.clone();
    assert!(session.process_key(keys::SPACE, 0));
    assert_eq!(session.take_commit().as_deref(), Some(default.as_str()));
    drop(session);
    assert_eq!(typed(rime, "huipiao").context().candidates[0].text, default);
}

/// 部分选词：先选的一段留在组字里不上屏，剩余拼写继续转换；整段确认后一起上屏。
#[test]
fn partial_selection_stays_in_the_composition() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let session = typed(rime, "zenmegeshi");
    let shown = session.context();
    let index = texts(&shown)
        .iter()
        .position(|text| *text == "怎么")
        .expect("怎么 on first page");
    assert!(session.select_on_page(index));
    assert_eq!(session.take_commit(), None);
    assert_eq!(session.input(), "zenmegeshi");
    let rest = session.context();
    assert!(rest.preedit.starts_with("怎么"), "{rest:?}");
    assert!(!rest.candidates.is_empty());
    assert!(session.process_key(keys::SPACE, 0));
    let commit = session.take_commit().expect("commit");
    assert!(commit.starts_with("怎么"), "{commit}");
    assert_eq!(commit.chars().count(), 4, "{commit}");
    assert!(session.context().preedit.is_empty());
}

/// 分页由内核持有：翻到下一页再翻回来，得到的是同一页。
#[test]
fn paging_round_trips() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let session = typed(rime, "shi");
    let first = session.context();
    assert_eq!(first.page_number, 0);
    assert!(!first.is_last_page);
    assert!(session.change_page(false));
    let second = session.context();
    assert_eq!(second.page_number, 1);
    assert_ne!(texts(&second), texts(&first));
    assert!(session.change_page(true));
    assert_eq!(session.context(), first);
    assert!(!session.change_page(true));
}

/// 删除学到的词条后，默认候选回到词库原来的顺序。
#[test]
fn deleting_a_learned_candidate_restores_the_default() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let session = typed(rime, "baozi");
    let shown = session.context();
    let (default, chosen) = (
        shown.candidates[0].text.clone(),
        shown.candidates[1].text.clone(),
    );
    assert!(session.select_on_page(1));
    assert_eq!(session.take_commit().as_deref(), Some(chosen.as_str()));
    drop(session);
    let learned = typed(rime, "baozi");
    assert_eq!(learned.context().candidates[0].text, chosen);
    assert!(learned.delete_on_page(0));
    drop(learned);
    assert_eq!(typed(rime, "baozi").context().candidates[0].text, default);
}

/// 本进程只能启动一次；重复启动报错而不是破坏已有状态。
#[test]
fn second_start_is_rejected() {
    let Some((_rime, _guard)) = fixture() else {
        return;
    };
    let root = root();
    let again = Rime::start(&Directories {
        library: root.join("librime/dist/lib/librime.1.dylib"),
        shared_data: root.join("shared"),
        user_data: root.join("wanxiang-template"),
        log: root.join("shared"),
    });
    assert!(matches!(again, Err(Error::AlreadyStarted)));
}
