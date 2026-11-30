//! 在真实 librime 与 Shurufa 自有方案上核对会话契约。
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
            .arg(root.join("template"))
            .arg(&target)
            .status()
            .ok()?;
        if !cloned.success() {
            return None;
        }
        // 用户目录里的静态词库包：启动时由 librime 编译并挂到主词库旁边。词是合成的，万象词库里没有。
        std::fs::write(
            target.join("shurufa_user.dict.yaml"),
            "---\nname: shurufa_user\nversion: \"1\"\nsort: by_weight\n...\n鲲鹏甲乙\tkūn péng jiǎ yǐ\t1\n",
        )
        .ok()?;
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
    let session = rime.create_session("shurufa").expect("session");
    for byte in input.bytes() {
        assert!(
            session.process_key(u32::from(byte), 0),
            "{input}: key not handled"
        );
    }
    session
}

fn texts(session: &Session, limit: usize) -> Vec<String> {
    session
        .candidates(0, limit)
        .into_iter()
        .map(|candidate| candidate.text)
        .collect()
}

/// 同一串输入在两个全新会话里给出完全相同的组字与候选；固定版本的方案对这些词的首选也是已知的。
#[test]
fn default_candidates_are_deterministic() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    assert!(rime.version().starts_with("1.17"), "{}", rime.version());
    for (input, expected) in [("yexiao", "夜宵"), ("juni", "拘泥"), ("jueyu", "绝育")] {
        let (first, second) = (typed(rime, input), typed(rime, input));
        assert_eq!(first.context(), second.context(), "{input}");
        assert_eq!(texts(&first, 20), texts(&second, 20), "{input}");
        assert_eq!(texts(&first, 1), [expected], "{input}");
        assert_eq!(first.context().highlighted, 0);
    }
}

/// 候选按绝对下标取：任意窗口都是同一个序列的切片，越过末尾时返回实际有的。
#[test]
fn candidate_windows_are_slices_of_one_list() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let session = typed(rime, "shi");
    let head = texts(&session, 18);
    assert_eq!(head.len(), 18);
    let window: Vec<String> = session
        .candidates(6, 6)
        .into_iter()
        .map(|candidate| candidate.text)
        .collect();
    assert_eq!(window, head[6..12]);
    assert!(session.candidates(1_000_000, 6).is_empty());
    assert!(typed(rime, "").candidates(0, 6).is_empty());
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
    assert_eq!(status.schema_id, "shurufa");
    let shown = session.context();
    assert!(shown.has_candidates);
    let highlighted = texts(&session, 1).remove(0);
    assert_eq!(shown.commit_preview, highlighted);
    assert!(session.process_key(keys::SPACE, 0));
    assert_eq!(session.take_commit().as_deref(), Some(highlighted.as_str()));
    assert_eq!(session.take_commit(), None);
    assert!(session.context().preedit.is_empty());
    assert!(!session.status().is_composing);
}

/// 移动高亮之后，空格上屏的是新高亮的那一条，而不是第一条。
#[test]
fn highlight_decides_what_space_commits() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    // 单音节的候选都覆盖整段输入，选哪一条都直接上屏。
    let session = typed(rime, "ma");
    let shown = texts(&session, 3);
    assert!(session.highlight(2));
    assert_eq!(session.context().highlighted, 2);
    assert!(!session.highlight(2), "高亮没有变化");
    assert!(session.process_key(keys::SPACE, 0));
    assert_eq!(session.take_commit().as_deref(), Some(shown[2].as_str()));
}

/// 明确改选：上屏的是选中的那一条，之后重输时它排在默认位置。
#[test]
fn explicit_selection_is_committed_and_learned() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let session = typed(rime, "changnian");
    let shown = texts(&session, 2);
    assert_eq!(
        shown[0].chars().count(),
        shown[1].chars().count(),
        "{shown:?}"
    );
    assert!(session.select(1));
    assert_eq!(session.take_commit().as_deref(), Some(shown[1].as_str()));
    drop(session);
    assert_eq!(texts(&typed(rime, "changnian"), 1), [shown[1].clone()]);
}

/// 默认接受不改变之后的默认候选。
#[test]
fn accepting_the_default_keeps_the_default() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let session = typed(rime, "huipiao");
    let before = texts(&session, 6);
    assert!(session.process_key(keys::SPACE, 0));
    assert_eq!(session.take_commit().as_deref(), Some(before[0].as_str()));
    drop(session);
    assert_eq!(texts(&typed(rime, "huipiao"), 6), before);
}

/// 部分选词：先选的一段留在组字里不上屏，剩余拼写继续转换；整段确认后一起上屏。
#[test]
fn partial_selection_stays_in_the_composition() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let session = typed(rime, "zenmegeshi");
    let index = texts(&session, 20)
        .iter()
        .position(|text| text == "怎么")
        .expect("怎么 among the first candidates");
    assert!(session.select(index));
    assert_eq!(session.take_commit(), None);
    assert_eq!(session.input(), "zenmegeshi");
    assert_eq!(session.caret(), "zenmegeshi".len());
    let rest = session.context();
    assert_eq!(&rest.preedit[..rest.selection.start], "怎么");
    assert_eq!(&rest.preedit[rest.selection.clone()], "ge shi");
    assert!(rest.has_candidates);
    assert_eq!(rest.highlighted, 0);
    assert!(session.process_key(keys::SPACE, 0));
    let commit = session.take_commit().expect("commit");
    assert!(commit.starts_with("怎么"), "{commit}");
    assert_eq!(commit.chars().count(), 4, "{commit}");
    assert!(session.context().preedit.is_empty());
}

/// 回车上屏原始输入，取消与退格只改组字、不产生上屏。
#[test]
fn editing_keys_follow_the_schema() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let session = typed(rime, "bianchui");
    assert!(session.process_key(keys::BACKSPACE, 0));
    assert_eq!(session.input(), "bianchu");
    assert_eq!(session.take_commit(), None);
    assert!(session.process_key(keys::RETURN, 0));
    assert_eq!(session.take_commit().as_deref(), Some("bianchu"));
    assert!(!session.status().is_composing);

    let session = typed(rime, "bianchui");
    assert!(session.process_key(keys::ESCAPE, 0));
    assert_eq!(session.take_commit(), None);
    assert!(session.input().is_empty());
    // 没有组字时这些键不归输入法处理。
    for key in [keys::SPACE, keys::BACKSPACE, keys::RETURN, keys::ESCAPE] {
        assert!(!session.process_key(key, 0));
    }
}

/// 手动键入的分隔符留在组字里，决定音节怎么切。
#[test]
fn typed_delimiter_splits_syllables() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let joined = typed(rime, "xian");
    let split = typed(rime, "xi'an");
    assert_eq!(joined.context().preedit, "xian");
    assert_eq!(split.context().preedit, "xi'an");
    assert_eq!(texts(&split, 1), ["西安"]);
    assert_ne!(texts(&joined, 1), texts(&split, 1));
}

/// 删除学到的词条后，默认候选回到词库原来的顺序。
#[test]
fn deleting_a_learned_candidate_restores_the_default() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    let session = typed(rime, "baozi");
    let before = texts(&session, 2);
    assert!(session.select(1));
    assert_eq!(session.take_commit().as_deref(), Some(before[1].as_str()));
    drop(session);
    let learned = typed(rime, "baozi");
    assert_eq!(texts(&learned, 1), [before[1].clone()]);
    assert!(learned.delete(0));
    drop(learned);
    assert_eq!(texts(&typed(rime, "baozi"), 2), before);
}

/// 用户目录里的词库包在启动时编译并生效：包里的词可以直接打出来，主词库原有的结果不受影响。
#[test]
fn a_user_pack_adds_its_words() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    assert_eq!(texts(&typed(rime, "kunpengjiayi"), 1), ["鲲鹏甲乙"]);
    assert_eq!(texts(&typed(rime, "kunpeng"), 1), ["鲲鹏"]);
    assert_eq!(texts(&typed(rime, "nihao"), 1), ["你好"]);
}

/// 没有部署的方案建不出会话：librime 自己会给出一个什么键都不处理的空会话，这里拦下来。
#[test]
fn an_undeployed_schema_is_rejected() {
    let Some((rime, _guard)) = fixture() else {
        return;
    };
    assert!(matches!(
        rime.create_session("no-such-schema"),
        Err(Error::Schema(name)) if name == "no-such-schema"
    ));
    assert!(rime.create_session("shurufa").is_ok());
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
        user_data: root.join("template"),
        log: root.join("shared"),
    });
    assert!(matches!(again, Err(Error::AlreadyStarted)));
}
