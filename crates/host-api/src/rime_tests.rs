//! librime 路径在 C ABI 上的操作序列验收：宿主实际调用的入口、真实 librime、随包的原会话资源。
//!
//! 需要 `scripts/prepare_rime.py` 准备好的 `target/rime/`，以及原会话的随包资源目录（环境变量
//! `SHURUFA_TEST_RESOURCES`，缺省取本机构建产物里的 `EngineResources`）；缺任何一样时每条测试打印
//! `skipped:` 后通过。librime 是进程级单例：本文件的测试共用一份克隆出来的用户目录，彼此串行，
//! 各自使用不同的输入。输入取自公开评测集，不含真实用户数据。

use super::*;
use std::ffi::{c_char, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

static SERIAL: Mutex<()> = Mutex::new(());
static USER: OnceLock<Option<tempfile::TempDir>> = OnceLock::new();

/// librime 视图的代次都不小于这个值（`rime_typing::GENERATION_BASE`）。
const RIME_GENERATION: u64 = 1 << 40;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn reply(pointer: *mut c_char) -> Value {
    assert!(!pointer.is_null());
    // SAFETY: 响应由同一 Host API 分配，只在这里接收和释放一次。
    let response = unsafe { CString::from_raw(pointer) };
    serde_json::from_slice(response.as_bytes()).unwrap()
}

fn value(pointer: *mut c_char) -> Value {
    let parsed = reply(pointer);
    assert_eq!(parsed["ok"], true, "{parsed}");
    parsed["value"].clone()
}

struct Typing {
    handle: u64,
    _state: tempfile::TempDir,
    _guard: MutexGuard<'static, ()>,
}

impl Drop for Typing {
    fn drop(&mut self) {
        reply(msime_client_destroy(self.handle));
    }
}

/// 选项文档里的 `rime` 对象；`user` 是本文件共用的那份克隆目录。
fn rime_options(user: &Path) -> Value {
    let root = workspace().join("target/rime");
    json!({
        "library": root.join("librime/dist/lib/librime.1.dylib"),
        "shared_data": root.join("shared"),
        "user_data": user.join("user"),
        "log": user,
        "schema": "shurufa",
    })
}

/// 建一个启用 librime 的会话并聚焦。
fn typing() -> Option<Typing> {
    let guard = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let root = workspace().join("target/rime");
    let resources = std::env::var_os("SHURUFA_TEST_RESOURCES").map_or_else(
        || workspace().join("target/macos-isolated/Shurufa.app/Contents/Resources/EngineResources"),
        PathBuf::from,
    );
    if !root.join(".ready").is_file() || !resources.is_dir() {
        eprintln!(
            "skipped: needs target/rime (scripts/prepare_rime.py) and the staged EngineResources"
        );
        return None;
    }
    let user = USER
        .get_or_init(|| {
            let user = tempfile::tempdir().ok()?;
            // APFS 克隆，瞬间完成且不占额外空间。
            std::process::Command::new("cp")
                .args(["-c", "-R"])
                .arg(root.join("template"))
                .arg(user.path().join("user"))
                .status()
                .ok()?
                .success()
                .then_some(user)
        })
        .as_ref()?;
    let state = tempfile::tempdir().unwrap();
    let request = json!({
        "resources": std::fs::canonicalize(resources).unwrap(),
        "state_root": state.path(),
        "edition": "shurufa",
    })
    .to_string();
    // SAFETY: UTF-8 缓冲区在同步调用期间有效。
    let mut options = value(unsafe { msime_client_prepare_host(request.as_ptr(), request.len()) });
    options["rime"] = rime_options(user.path());
    let document = options.to_string();
    // SAFETY: 同上。
    let created = value(unsafe { msime_client_create(document.as_ptr(), document.len()) });
    let handle = created["session"].as_u64().unwrap();
    value(msime_client_focus(handle, true));
    Some(Typing {
        handle,
        _state: state,
        _guard: guard,
    })
}

impl Typing {
    fn character(&self, byte: u8) -> Value {
        value(msime_client_character(
            self.handle,
            byte,
            byte.is_ascii_uppercase(),
        ))
    }

    /// 逐键键入，返回最后一次的迁移。
    fn keys(&self, keys: &str) -> Value {
        let mut last = Value::Null;
        for byte in keys.bytes() {
            last = self.character(byte);
            assert_eq!(last["handled"], true, "{keys}: {last}");
            assert!(last["commit"].is_null(), "{keys}: {last}");
        }
        last
    }

    fn command(&self, command: u32) -> Value {
        value(msime_client_command(self.handle, command))
    }

    fn view(&self) -> Value {
        value(msime_client_view(self.handle))
    }
}

fn texts(view: &Value) -> Vec<String> {
    view["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|candidate| candidate["text"].as_str().unwrap().to_owned())
        .collect()
}

fn idle(view: &Value) -> bool {
    view["candidates"].as_array().unwrap().is_empty()
        && view["editing_text"] == ""
        && view["preedit"] == ""
        && view.get("phrase_prefix").is_none()
}

const SPACE: u32 = 1;
const RETURN: u32 = 2;
const ESCAPE: u32 = 3;
const BACKSPACE: u32 = 0;
const NEXT_PAGE: u32 = 100;
const PREVIOUS_PAGE: u32 = 101;
const NEXT_CANDIDATE: u32 = 102;
const PREVIOUS_CANDIDATE: u32 = 103;
const MOVE_LEFT: u32 = 4;

/// 候选行的 `source`：内联 Emoji（`CandidateSource::Emoji`）。
const EMOJI: u8 = 6;
/// 候选行的 `source`：英文单词补全（`CandidateSource::EnglishDictionary`）。
const ENGLISH: u8 = 4;

/// 键入拼音后视图由 librime 给出：组字、候选、页与身份都齐全，空格上屏高亮项后回到空闲。
#[test]
fn composition_view_and_default_commit() {
    let Some(typing) = typing() else { return };
    let view = typing.keys("nihao")["view"].clone();
    assert_eq!(view["preedit"], "ni'hao");
    assert_eq!(view["editing_text"], "nihao");
    assert_eq!(view["caret_position"], 5);
    // 与原会话的拼音视图一致：分隔符不列进 spelling_symbols（只有字形筛选的 Tab），reading 两项留空。
    assert_eq!(view["spelling_symbols"], "\t");
    assert_eq!(view["reading"], "");
    assert_eq!(view["display_reading"], "");
    assert_eq!(view["local_mode"], "none");
    assert_eq!(view["page"], 0);
    assert!(view.get("provisional").is_none(), "{view}");
    assert!(view["generation"].as_u64().unwrap() >= RIME_GENERATION);
    let page_size = view["page_size"].as_u64().unwrap() as usize;
    let rows = view["candidates"].as_array().unwrap();
    assert_eq!(rows.len(), page_size);
    assert_eq!(rows[0]["text"], "你好");
    // 第 3 格是「你好」投影出的 Emoji：它不是 librime 的候选，身份另算；其余各格的绝对下标连续。
    let mut index = 0;
    for (position, row) in rows.iter().enumerate() {
        if position == 2 {
            assert_eq!(row["source"], EMOJI, "{row}");
            assert!(row["id"]["index"].as_u64().unwrap() >= 1 << 32);
        } else {
            assert_eq!(row["id"]["index"], index);
            index += 1;
        }
        assert_eq!(row["id"]["generation"], view["generation"]);
        assert_eq!(row["id"]["session"], view["session"]);
        assert_eq!(row["highlighted"], position == 0);
    }
    assert_eq!(typing.view(), view, "读视图不改变视图");

    let committed = typing.command(SPACE);
    assert_eq!(committed["handled"], true);
    assert_eq!(committed["commit"], "你好");
    assert_eq!(committed["commit_context"]["local_mode"], "none");
    assert!(idle(&committed["view"]), "{committed}");
    assert!(committed["view"]["generation"].as_u64().unwrap() < RIME_GENERATION);
}

/// 默认上屏的文字与轮询、冲刷、等待的时机无关：候选是同步给出的，没有后来的结果会改写它。
#[test]
fn default_commit_does_not_depend_on_timing() {
    let Some(typing) = typing() else { return };
    let shown = typing.keys("yexiao")["view"].clone();
    for _ in 0..3 {
        let polled = value(msime_client_poll_neural(typing.handle));
        assert_eq!(polled["ready"], false);
        assert_eq!(polled["moved"], false);
        assert_eq!(polled["provisional"], false);
        let flushed = value(msime_client_flush_provisional_neural(typing.handle));
        assert_eq!(flushed["flushed"], false);
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert_eq!(typing.view(), shown);
    }
    assert!(value(msime_client_take_neural_request(typing.handle)).is_null());
    // 宿主照常请求启用神经服务：这条路径上不建客户端，也不拉起服务进程。
    let config = br#"{"enabled":true}"#;
    // SAFETY: 缓冲区在同步调用期间有效，不注册唤醒回调。
    let neural = value(unsafe {
        ffi::neural::msime_client_configure_neural_service(
            typing.handle,
            config.as_ptr(),
            config.len(),
            None,
            std::ptr::null_mut(),
        )
    });
    assert_eq!(
        neural,
        json!({"available": false, "enabled": false, "pid": 0})
    );
    assert_eq!(typing.view(), shown);
    assert_eq!(typing.command(SPACE)["commit"], "夜宵");

    // 键入后立刻确认，结果相同。
    typing.keys("yexiao");
    assert_eq!(typing.command(SPACE)["commit"], "夜宵");
}

/// 明确改选：上屏的是选中的那一条，之后重输时它排在默认位置；过期的候选身份被拒绝且不改变组字。
#[test]
fn explicit_selection_commits_the_chosen_candidate_and_is_learned() {
    let Some(typing) = typing() else { return };
    let first = typing.keys("jika")["view"].clone();
    let view = typing.character(b'n')["view"].clone();
    let before = texts(&view);
    assert_eq!(
        before[0].chars().count(),
        before[1].chars().count(),
        "{before:?}"
    );

    let stale = reply(msime_client_select(
        typing.handle,
        first["generation"].as_u64().unwrap(),
        1,
    ));
    assert_eq!(stale["ok"], false, "{stale}");
    assert_eq!(
        stale["error"],
        "candidate belongs to an expired view or another session"
    );
    let unchanged = typing.view();
    assert_eq!(texts(&unchanged), before);
    assert_eq!(unchanged["editing_text"], "jikan");

    let chosen = value(msime_client_select(
        typing.handle,
        unchanged["generation"].as_u64().unwrap(),
        1,
    ));
    assert_eq!(chosen["commit"], before[1].as_str());
    assert!(idle(&chosen["view"]));
    assert_eq!(texts(&typing.keys("jikan")["view"])[0], before[1]);
    typing.command(ESCAPE);
}

/// 部分选词：先选的一段进 `phrase_prefix`、不上屏，剩余拼写继续转换；整段确认后一起上屏。
#[test]
fn partial_selection_is_held_until_the_phrase_completes() {
    let Some(typing) = typing() else { return };
    typing.keys("zenmegeshi");
    let all = value(msime_client_all_candidates(typing.handle));
    let row = all["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == "怎么")
        .expect("怎么 among the candidates")
        .clone();
    let held = value(msime_client_select_any_candidate(
        typing.handle,
        all["generation"].as_u64().unwrap(),
        row["id"]["index"].as_u64().unwrap() as usize,
    ));
    assert_eq!(held["handled"], true);
    assert!(held["commit"].is_null(), "{held}");
    let view = &held["view"];
    assert_eq!(view["phrase_prefix"], "怎么");
    assert_eq!(view["preedit"], "ge'shi");
    assert_eq!(view["editing_text"], "geshi");
    assert_eq!(view["caret_position"], 5);
    assert_eq!(view["page"], 0);
    assert_eq!(view["candidates"][0]["highlighted"], true);

    let committed = typing.command(SPACE);
    let commit = committed["commit"].as_str().unwrap();
    assert!(commit.starts_with("怎么"), "{commit}");
    assert_eq!(commit.chars().count(), 4, "{commit}");
    assert!(idle(&committed["view"]));
}

/// 翻页与移动高亮按宿主的页大小进行，候选身份是整代里的绝对下标；空格上屏新高亮的那一条。
#[test]
fn paging_follows_the_host_page_size() {
    let Some(typing) = typing() else { return };
    value(msime_client_set_candidate_page_size(typing.handle, 4));
    let first = typing.keys("shi")["view"].clone();
    assert_eq!(first["page_size"], 4);
    assert_eq!(texts(&first).len(), 4);
    assert_eq!(first["page_count"], 2);

    let second = typing.command(NEXT_PAGE)["view"].clone();
    assert_eq!(second["page"], 1);
    assert_eq!(second["page_count"], 3);
    assert_eq!(second["candidates"][0]["id"]["index"], 4);
    assert_eq!(second["candidates"][0]["highlighted"], true);
    assert_ne!(second["generation"], first["generation"]);
    let all = value(msime_client_all_candidates(typing.handle));
    let all = texts(&all);
    assert_eq!(all[..4], texts(&first)[..]);
    assert_eq!(all[4..8], texts(&second)[..]);

    let moved = typing.command(NEXT_CANDIDATE)["view"].clone();
    assert_eq!(moved["page"], 1);
    assert_eq!(moved["candidates"][1]["highlighted"], true);
    let back = typing.command(PREVIOUS_PAGE)["view"].clone();
    assert_eq!(back["page"], 0);
    assert_eq!(texts(&back), texts(&first));
    assert_eq!(typing.command(PREVIOUS_PAGE)["view"]["page"], 0);

    typing.command(NEXT_PAGE);
    typing.command(NEXT_CANDIDATE);
    assert_eq!(typing.command(SPACE)["commit"], all[5].as_str());
}

/// 组字中的标点先结束组字，再按原有的标点设置给出标点；分隔符留在组字里。
#[test]
fn punctuation_finishes_the_composition() {
    let Some(typing) = typing() else { return };
    typing.keys("wocang");
    let chinese = value(msime_client_punctuation(typing.handle, b','));
    assert_eq!(chinese["handled"], true);
    assert_eq!(chinese["commit"], "窝藏，");
    assert!(idle(&chinese["view"]));

    typing.keys("wocang");
    let literal = value(msime_client_punctuation_ascii(typing.handle, b','));
    assert_eq!(literal["commit"], "窝藏,");
    assert!(idle(&literal["view"]));

    // 空闲时的标点仍由原会话处理。
    assert_eq!(
        value(msime_client_punctuation(typing.handle, b','))["commit"],
        "，"
    );

    typing.keys("xi");
    let split = value(msime_client_punctuation(typing.handle, b'\''));
    assert!(split["commit"].is_null(), "{split}");
    assert_eq!(split["view"]["preedit"], "xi'");
    assert_eq!(texts(&typing.keys("an")["view"])[0], "西安");
    typing.command(ESCAPE);
}

/// 回车上屏原始输入，退格删一个字母，取消与失焦丢弃组字，都不留下残余状态。
#[test]
fn editing_commands_and_focus_loss() {
    let Some(typing) = typing() else { return };
    typing.keys("bianchui");
    let erased = typing.command(BACKSPACE);
    assert_eq!(erased["handled"], true);
    assert_eq!(erased["view"]["editing_text"], "bianchu");
    let raw = typing.command(RETURN);
    assert_eq!(raw["commit"], "bianchu");
    assert!(idle(&raw["view"]));

    typing.keys("bianchui");
    let cancelled = typing.command(ESCAPE);
    assert_eq!(cancelled["handled"], true);
    assert!(cancelled["commit"].is_null());
    assert!(idle(&cancelled["view"]));

    typing.keys("bianchui");
    let blurred = value(msime_client_focus(typing.handle, false));
    assert!(blurred["commit"].is_null(), "{blurred}");
    assert!(idle(&blurred["view"]));
    assert_eq!(blurred["view"]["focused"], false);
    // 没有焦点时不接受按键。
    assert_eq!(typing.character(b'a')["handled"], false);
    assert!(idle(
        &value(msime_client_focus(typing.handle, true))["view"]
    ));
    assert_eq!(texts(&typing.keys("bianchui")["view"])[0], "边陲");
    typing.command(ESCAPE);
}

/// 建议不占编号，但必须生成有效的选择提交及输出上下文。
#[test]
fn chime_commit_observes_generation_and_keeps_output_context() {
    let Some(typing) = typing() else { return };
    let current = typing.keys("dangqianma");
    let generation = current["view"]["generation"].as_u64().unwrap();
    let text = "当前吗";
    let pick = |generation| {
        // SAFETY: 文本在同步调用期间有效，测试不要求分配错误字符串。
        unsafe {
            ffi::snapshot::shurufa_session_select_chime(
                typing.handle,
                generation,
                text.as_ptr(),
                text.len(),
                std::ptr::null_mut(),
            )
        }
    };
    assert!(pick(generation - 1).is_null());
    let selected = pick(generation);
    assert!(!selected.is_null());
    // SAFETY: 会话仍在，同一缓冲区尚未收到下一次派发。
    let selected = unsafe { &*selected };
    assert!(selected.handled && selected.has_commit && selected.has_commit_context);
    assert!(selected.commit_context.typing_statistics);
    assert_eq!(
        selected.commit_context.scheme,
        current["view"]["scheme"].as_u64().unwrap() as u8
    );
    assert_eq!(
        unsafe { std::slice::from_raw_parts(selected.commit.ptr, selected.commit.len) },
        text.as_bytes()
    );
    assert!(pick(generation).is_null());
}

/// 零拷贝快照入口与 JSON 入口走同一条路径。
#[test]
fn snapshot_entry_points_share_the_path() {
    let Some(typing) = typing() else { return };
    let text = |slice: ffi::snapshot::ShurufaStringSlice| {
        if slice.len == 0 {
            return String::new();
        }
        // SAFETY: 快照借用会话的缓冲区，在下一次调用之前有效；这里立即复制。
        String::from_utf8(unsafe { std::slice::from_raw_parts(slice.ptr, slice.len) }.to_vec())
            .unwrap()
    };
    let mut error: *mut c_char = std::ptr::null_mut();
    for byte in *b"juni" {
        // SAFETY: `error` 可写；返回的快照只在下一次调用之前读取。
        let snapshot = unsafe {
            ffi::snapshot::shurufa_session_character(typing.handle, byte, false, &mut error)
        };
        assert!(!snapshot.is_null());
        // SAFETY: 非空快照指向会话缓冲区里的有效结构。
        assert!(unsafe { (*snapshot).handled });
    }
    // SAFETY: 同上。
    let view = unsafe { &*ffi::snapshot::shurufa_session_view(typing.handle, &mut error) };
    assert!(view.generation >= RIME_GENERATION);
    assert!(!view.provisional);
    assert_eq!(text(view.preedit), "ju'ni");
    assert_eq!(text(view.editing_text), "juni");
    assert_eq!(text(view.spelling_symbols), "\t");
    assert_eq!(text(view.reading), "");
    assert!(view.candidates_len > 0);
    // SAFETY: `candidates` 指向 `candidates_len` 个元素。
    let first = unsafe { &*view.candidates };
    assert_eq!(text(first.text), "拘泥");
    assert!(first.highlighted);
    let (generation, index) = (first.generation, first.index);

    let (mut ready, mut moved) = (true, true);
    // SAFETY: 输出指针都可写。
    let polled = unsafe {
        &*ffi::snapshot::shurufa_session_poll_neural(
            typing.handle,
            &mut ready,
            &mut moved,
            &mut error,
        )
    };
    assert!(!ready && !moved);
    assert_eq!(polled.generation, generation);

    // SAFETY: 同上。
    let selected = unsafe {
        &*ffi::snapshot::shurufa_session_select(typing.handle, generation, index, &mut error)
    };
    assert!(selected.handled && selected.has_commit);
    assert_eq!(text(selected.commit), "拘泥");
    assert_eq!(selected.view.candidates_len, 0);
    assert!(error.is_null(), "{:?}", unsafe { CStr::from_ptr(error) });
}

/// 同一时刻只有一方持有组字：大写字母开头的临时英文整段留在原会话，结束后小写字母又回到 librime。
#[test]
fn uppercase_entry_stays_with_the_original_session() {
    let Some(typing) = typing() else { return };
    let started = typing.character(b'A');
    assert_eq!(started["handled"], true);
    assert_eq!(started["view"]["editing_text"], "A");
    assert!(started["view"]["generation"].as_u64().unwrap() < RIME_GENERATION);
    let continued = typing.character(b'b');
    assert_eq!(continued["view"]["editing_text"], "Ab");
    assert!(continued["view"]["generation"].as_u64().unwrap() < RIME_GENERATION);
    assert_eq!(typing.command(SPACE)["commit"], "Ab");

    let pinyin = typing.character(b'b');
    assert!(pinyin["view"]["generation"].as_u64().unwrap() >= RIME_GENERATION);
    assert_eq!(pinyin["view"]["editing_text"], "b");
    typing.command(ESCAPE);
    assert!(idle(&typing.view()));
}

/// 组字中遇到不属于拼写的键：先上屏组字，键本身接在后面，一次上屏、顺序不乱；
/// 空闲时这些键与原来一样不归输入法处理。
#[test]
fn keys_outside_the_spelling() {
    let Some(typing) = typing() else { return };
    // 已经确认过一段词之后来了大写字母：先上屏组字，字母接在后面。
    typing.keys("zenmegeshi");
    let all = value(msime_client_all_candidates(typing.handle));
    let row = all["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == "怎么")
        .expect("怎么 among the candidates")
        .clone();
    value(msime_client_select_any_candidate(
        typing.handle,
        all["generation"].as_u64().unwrap(),
        row["id"]["index"].as_u64().unwrap() as usize,
    ));
    let pushed = typing.character(b'H');
    assert_eq!(pushed["handled"], true);
    let commit = pushed["commit"].as_str().unwrap();
    assert!(
        commit.starts_with("怎么") && commit.ends_with('H'),
        "{commit}"
    );
    assert!(idle(&pushed["view"]));

    // `/` 在组字中只是标点，不打开原会话的任何模式；之后的字母照常是拼音。
    typing.keys("ta");
    let slash = value(msime_client_punctuation(typing.handle, b'/'));
    assert_eq!(slash["commit"], "他/");
    assert!(idle(&slash["view"]));
    assert_eq!(texts(&typing.keys("ta")["view"])[0], "他");
    typing.command(ESCAPE);

    for unhandled in [
        typing.character(b'1'),
        typing.command(SPACE),
        typing.command(BACKSPACE),
        typing.command(RETURN),
    ] {
        assert_eq!(unhandled["handled"], false, "{unhandled}");
        assert!(unhandled["commit"].is_null());
    }
}

/// 数字键选当前页的候选，结束组字的命令按高亮与默认候选上屏；开着生命周期反馈时路径相同。
#[test]
fn digit_selection_finish_and_lifecycle() {
    let Some(typing) = typing() else { return };
    assert_eq!(msime_client_set_lifecycle(typing.handle, 0x1), 0x1);
    let view = typing.keys("tamen")["view"].clone();
    let shown = texts(&view);
    // 第 2 格是英文补全，第 3 格是 librime 的候选：数字键选的都是页面上那一格。
    assert_eq!(view["candidates"][1]["source"], ENGLISH, "{shown:?}");
    assert_eq!(
        shown[0].chars().count(),
        shown[2].chars().count(),
        "{shown:?}"
    );
    for (key, row) in [(b'2', 1), (b'3', 2)] {
        typing.command(ESCAPE);
        typing.keys("tamen");
        let picked = typing.character(key);
        assert_eq!(picked["handled"], true);
        assert_eq!(picked["commit"], shown[row].as_str());
        assert!(idle(&picked["view"]));
    }

    typing.keys("haode");
    // 9 是「结束组字」（`MSIME_FINISH_COMPOSITION`）。
    let finished = typing.command(9);
    assert_eq!(finished["handled"], true);
    assert_eq!(finished["commit"], "好的");
    assert!(idle(&finished["view"]));
}

/// 用户目录的准备：建目录，把语法模型链接到已安装的资源包；资源包换了位置就改链接，
/// 用户自己放的同名文件不动，没装资源包时不留链接。
#[test]
fn user_data_is_prepared_before_librime_starts() {
    let root = tempfile::tempdir().unwrap();
    let options = rime_typing::RimeOptions {
        context_ranking: false,
        library: String::new(),
        shared_data: String::new(),
        user_data: root.path().join("rime").to_str().unwrap().to_owned(),
        log: root.path().join("rime/log").to_str().unwrap().to_owned(),
        schema: "shurufa".to_owned(),
    };
    let link = root.path().join("rime/model.gram");
    rime_typing::prepare_user_data(&options, None).unwrap();
    assert!(root.path().join("rime/log").is_dir());
    assert!(std::fs::symlink_metadata(&link).is_err());

    let (first, second) = (
        root.path().join("a/model.gram"),
        root.path().join("b/model.gram"),
    );
    for pack in [&first, &second] {
        std::fs::create_dir_all(pack.parent().unwrap()).unwrap();
        std::fs::write(pack, pack.to_str().unwrap()).unwrap();
    }
    rime_typing::prepare_user_data(&options, Some(&first)).unwrap();
    assert_eq!(std::fs::read_link(&link).unwrap(), first);
    rime_typing::prepare_user_data(&options, Some(&first)).unwrap();
    rime_typing::prepare_user_data(&options, Some(&second)).unwrap();
    assert_eq!(std::fs::read_link(&link).unwrap(), second);

    std::fs::remove_file(&link).unwrap();
    std::fs::write(&link, "own").unwrap();
    rime_typing::prepare_user_data(&options, Some(&first)).unwrap();
    assert_eq!(std::fs::read_to_string(&link).unwrap(), "own");
}

/// 同一串拼音在两个内核上给宿主的视图：除了代次、会话号、总页数、拼写符号和候选编码，逐字段相同。
/// 宿主按这些字段画组字与候选，哪一项对不上都会表现为显示或光标错位。
#[test]
fn composition_view_matches_the_original_session() {
    let Some(typing) = typing() else { return };
    let rime = typing.keys("nihao")["view"].clone();
    typing.command(ESCAPE);

    // 同一份随包资源上的原会话，作对照。
    let state = tempfile::tempdir().unwrap();
    let resources =
        SESSIONS.with(|sessions| sessions.borrow()[&typing.handle].options.resources.clone());
    let request = json!({"resources": resources, "state_root": state.path(), "edition": "shurufa"})
        .to_string();
    // SAFETY: UTF-8 缓冲区在同步调用期间有效。
    let options = value(unsafe { msime_client_prepare_host(request.as_ptr(), request.len()) });
    let document = options.to_string();
    // SAFETY: 同上。
    let created = value(unsafe { msime_client_create(document.as_ptr(), document.len()) });
    let handle = created["session"].as_u64().unwrap();
    value(msime_client_focus(handle, true));
    let mut legacy = Value::Null;
    for byte in *b"nihao" {
        legacy = value(msime_client_character(handle, byte, false))["view"].clone();
    }
    reply(msime_client_destroy(handle));

    let differing = [
        "generation",
        "session",
        "page_count",
        "spelling_symbols",
        "candidates",
    ];
    for (key, expected) in legacy.as_object().unwrap() {
        if !differing.contains(&key.as_str()) {
            assert_eq!(&rime[key], expected, "{key}");
        }
    }
    assert_eq!(
        rime.as_object().unwrap().keys().collect::<Vec<_>>(),
        legacy.as_object().unwrap().keys().collect::<Vec<_>>()
    );
    let (first, expected) = (&rime["candidates"][0], &legacy["candidates"][0]);
    for key in ["text", "annotation", "corrected", "highlighted", "source"] {
        assert_eq!(first[key], expected[key], "{key}");
    }
    assert_eq!(first["id"]["index"], expected["id"]["index"]);
}

/// librime 起不来时会话照样建成，拼音由原有内核处理：换内核是可选项，不能因此打不了字。
#[test]
fn a_session_falls_back_when_librime_cannot_start() {
    let Some(typing) = typing() else { return };
    let resources =
        SESSIONS.with(|sessions| sessions.borrow()[&typing.handle].options.resources.clone());
    let state = tempfile::tempdir().unwrap();
    let request = json!({"resources": resources, "state_root": state.path(), "edition": "shurufa"})
        .to_string();
    // SAFETY: UTF-8 缓冲区在同步调用期间有效。
    let mut options = value(unsafe { msime_client_prepare_host(request.as_ptr(), request.len()) });
    // 本进程的 librime 已经启动，方案名不存在时建会话失败。
    options["rime"] = json!({
        "library": "/nonexistent/librime.1.dylib",
        "shared_data": state.path(),
        "user_data": state.path().join("rime"),
        "log": state.path().join("rime/log"),
        "schema": "no-such-schema",
        "context_ranking": true,
    });
    let document = options.to_string();
    // SAFETY: 同上。
    let created = value(unsafe { msime_client_create(document.as_ptr(), document.len()) });
    let handle = created["session"].as_u64().unwrap();
    value(msime_client_focus(handle, true));
    assert!(!shurufa_session_ranks_context_for_key(handle, b'n'));
    let mut view = Value::Null;
    for byte in *b"nihao" {
        view = value(msime_client_character(handle, byte, false))["view"].clone();
    }
    assert!(view["generation"].as_u64().unwrap() < RIME_GENERATION);
    assert_eq!(view["candidates"][0]["text"], "你好");
    reply(msime_client_destroy(handle));
}

/// librime 的方案只有全拼：会话用双拼时，拼音照旧由原有内核处理。
#[test]
fn shuangpin_stays_with_the_original_session() {
    let Some(typing) = typing() else { return };
    let resources =
        SESSIONS.with(|sessions| sessions.borrow()[&typing.handle].options.resources.clone());
    let user = USER.get().and_then(Option::as_ref).unwrap();
    let state = tempfile::tempdir().unwrap();
    let request = json!({"resources": resources, "state_root": state.path(), "edition": "shurufa"})
        .to_string();
    // SAFETY: UTF-8 缓冲区在同步调用期间有效。
    let mut options = value(unsafe { msime_client_prepare_host(request.as_ptr(), request.len()) });
    options["rime"] = rime_options(user.path());
    options["preferences"]["scheme"] = json!("shuangpin");
    options["rime"]["context_ranking"] = json!(true);
    let document = options.to_string();
    // SAFETY: 同上。
    let created = value(unsafe { msime_client_create(document.as_ptr(), document.len()) });
    let handle = created["session"].as_u64().unwrap();
    value(msime_client_focus(handle, true));
    assert_eq!(created["scheme"], SchemeType::Shuangpin as u8);
    assert!(!shurufa_session_ranks_context_for_key(handle, b'n'));
    let left = "合成双拼前文";
    // SAFETY: 字符串在同步派发期间有效。
    assert_eq!(
        value(unsafe { shurufa_session_set_key_context(handle, b'n', left.as_ptr(), left.len()) }),
        true
    );
    SESSIONS.with(|sessions| {
        assert_eq!(
            sessions.borrow()[&handle].runtime.neural_prefill_context(),
            left
        )
    });
    let view = value(msime_client_character(handle, b'n', false))["view"].clone();
    assert!(view["generation"].as_u64().unwrap() < RIME_GENERATION);
    assert_eq!(view["editing_text"], "n");
    reply(msime_client_destroy(handle));
}

const TAB: u8 = b'\t';

fn all_texts(typing: &Typing) -> Vec<String> {
    texts(&value(msime_client_all_candidates(typing.handle)))
}

/// Tab 字形筛选：Tab 进入，小写字母是筛选码，候选只留首字合码的；码不进组字原文，只接在预编辑后面。
/// 筛不出候选的字母不收，大写字母与 Tab 被吞掉，退格先删码、删光后再按一次退出。
#[test]
fn tab_filters_candidates_by_the_first_character() {
    let Some(typing) = typing() else { return };
    let before = typing.keys("shi")["view"].clone();
    assert_eq!(before["spelling_symbols"], "\t");
    let unfiltered = all_texts(&typing);
    for word in ["是", "十", "示"] {
        assert!(unfiltered.iter().any(|text| text == word), "{word}");
    }

    let entered = typing.character(TAB);
    assert_eq!(entered["handled"], true);
    assert!(entered["commit"].is_null());
    assert_eq!(entered["view"]["preedit"], "shi｜");
    assert_eq!(entered["view"]["editing_text"], "shi");
    assert_eq!(entered["view"]["caret_position"], 3);
    assert_eq!(entered["view"]["spelling_symbols"], "\t");
    assert_eq!(texts(&entered["view"]), texts(&before));

    // 横起笔：十、示留下，是（竖起笔）被筛掉；高亮落在筛出的第一条上。
    let horizontal = typing.character(b'h')["view"].clone();
    assert_eq!(horizontal["preedit"], "shi｜h");
    assert_eq!(horizontal["editing_text"], "shi");
    assert_eq!(horizontal["page"], 0);
    assert_eq!(horizontal["candidates"][0]["highlighted"], true);
    let kept = all_texts(&typing);
    assert!(kept.iter().any(|text| text == "十") && kept.iter().any(|text| text == "示"));
    assert!(!kept.iter().any(|text| text == "是"));
    assert!(kept.len() < unfiltered.len());

    // 横竖：示（横横）也被筛掉。
    typing.character(b's');
    let narrowed = all_texts(&typing);
    assert!(narrowed.iter().any(|text| text == "十"));
    assert!(!narrowed.iter().any(|text| text == "示"));

    // 大写字母和 Tab 不改变筛选；一条都筛不出的字母不收。
    for swallowed in [b'H', TAB] {
        let view = typing.character(swallowed)["view"].clone();
        assert_eq!(view["preedit"], "shi｜hs");
        assert_eq!(texts(&view), texts(&typing.view()));
    }
    let mut longest = String::new();
    for _ in 0..12 {
        longest = typing.character(b'z')["view"]["preedit"]
            .as_str()
            .unwrap()
            .to_owned();
    }
    assert!(
        longest.chars().count() < "shi｜hs".chars().count() + 12,
        "{longest}"
    );
    assert!(!texts(&typing.view()).is_empty());

    // 退格逐个删码，删光后再按一次退出筛选；组字原文始终没变。
    let mut view = typing.view();
    while view["preedit"] != "shi｜" {
        view = typing.command(BACKSPACE)["view"].clone();
        assert_eq!(view["editing_text"], "shi");
    }
    assert_eq!(texts(&view), texts(&before));
    let left = typing.command(BACKSPACE)["view"].clone();
    assert_eq!(left["preedit"], "shi");
    assert_eq!(left["editing_text"], "shi");
    assert_eq!(typing.command(BACKSPACE)["view"]["editing_text"], "sh");
    typing.command(ESCAPE);
}

/// 筛选里的空格上屏筛出的高亮项，翻页与移动高亮都在筛过的序列上，候选身份仍是 librime 的绝对下标。
#[test]
fn filtered_candidates_page_and_commit() {
    let Some(typing) = typing() else { return };
    value(msime_client_set_candidate_page_size(typing.handle, 3));
    typing.keys("shi");
    typing.character(TAB);
    let first = typing.character(b'h')["view"].clone();
    let kept = all_texts(&typing);
    assert_eq!(texts(&first), kept[..3]);
    let indices = |view: &Value| -> Vec<u64> {
        view["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"]["index"].as_u64().unwrap())
            .collect()
    };
    assert!(indices(&first).windows(2).all(|pair| pair[0] < pair[1]));
    assert!(indices(&first)[2] > 2, "筛过的候选不是连续的前三条");

    let second = typing.command(NEXT_PAGE)["view"].clone();
    assert_eq!(second["page"], 1);
    assert_eq!(texts(&second), kept[3..6]);
    assert_eq!(second["candidates"][0]["highlighted"], true);
    assert_eq!(second["preedit"], "shi｜h");
    let moved = typing.command(NEXT_CANDIDATE)["view"].clone();
    assert_eq!(moved["candidates"][1]["highlighted"], true);
    assert_eq!(texts(&typing.command(PREVIOUS_PAGE)["view"]), kept[..3]);

    typing.command(NEXT_PAGE);
    let committed = typing.command(SPACE);
    assert_eq!(committed["commit"], kept[3].as_str());
    assert!(idle(&committed["view"]));

    // 数字键选的是筛过的这一页上的候选。
    typing.keys("shi");
    typing.character(TAB);
    typing.character(b'h');
    let kept = all_texts(&typing);
    assert_eq!(typing.character(b'2')["commit"], kept[1].as_str());
}

/// 先选过一段词之后按 Tab 仍然进入筛选，筛的是剩余拼音的候选——这是最初报告的「Tab 变翻页」。
#[test]
fn tab_filters_after_a_partial_selection() {
    let Some(typing) = typing() else { return };
    typing.keys("zenmegeshi");
    let all = value(msime_client_all_candidates(typing.handle));
    let row = all["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == "怎么")
        .expect("怎么 among the candidates")
        .clone();
    let held = value(msime_client_select_any_candidate(
        typing.handle,
        all["generation"].as_u64().unwrap(),
        row["id"]["index"].as_u64().unwrap() as usize,
    ));
    assert_eq!(held["view"]["phrase_prefix"], "怎么");
    assert_eq!(held["view"]["spelling_symbols"], "\t");
    let rest = all_texts(&typing);
    assert!(rest.iter().any(|text| text == "格式"), "{rest:?}");

    let entered = typing.character(TAB)["view"].clone();
    assert_eq!(entered["phrase_prefix"], "怎么");
    assert_eq!(entered["preedit"], "ge'shi｜");
    assert_eq!(entered["page"], 0);
    // 撇起笔：「个」开头的留下，「格」（横起笔）开头的被筛掉。
    let filtered = typing.character(b'p')["view"].clone();
    assert_eq!(filtered["preedit"], "ge'shi｜p");
    let kept = all_texts(&typing);
    assert!(kept.iter().all(|text| !text.starts_with('格')), "{kept:?}");
    assert!(kept.iter().any(|text| text.starts_with('个')), "{kept:?}");
    let commit = typing.command(SPACE)["commit"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    // 筛出的首条若只盖住一部分拼音，剩下的继续组字；整段上屏时以「怎么」开头。
    if commit.is_empty() {
        assert_eq!(
            typing.view()["phrase_prefix"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            3
        );
        typing.command(ESCAPE);
    } else {
        assert!(commit.starts_with("怎么"), "{commit}");
    }
}

/// 固定排位与置顶：把一条候选固定到第 N 位后，同一段拼音下它一直在那一格并带着位置标记；
/// 固定在第 1 位的就是空格上屏的那一条；取消后恢复 librime 的顺序；别的拼音不受影响。
#[test]
fn fixed_positions_arrange_the_first_page() {
    let Some(typing) = typing() else { return };
    let before = typing.keys("mafan")["view"].clone();
    let original = texts(&before);
    let generation = before["generation"].as_u64().unwrap();
    // 把第 4 条固定到第 2 位。
    let fixed = value(msime_client_fix_candidate_position(
        typing.handle,
        generation,
        3,
        2,
    ));
    assert_eq!(fixed["handled"], true);
    let arranged = texts(&fixed["view"]);
    assert_eq!(arranged[0], original[0]);
    assert_eq!(arranged[1], original[3]);
    assert_eq!(arranged[2], original[1]);
    assert_eq!(fixed["view"]["candidates"][1]["fixed_position"], 2);
    assert_eq!(fixed["view"]["candidates"][1]["id"]["index"], 3);
    assert!(fixed["view"]["candidates"][0]
        .get("fixed_position")
        .is_none());
    typing.command(ESCAPE);

    // 重新键入：排法还在，翻页不重不漏。
    let again = typing.keys("mafan")["view"].clone();
    assert_eq!(texts(&again), arranged);
    let mut seen = texts(&again);
    seen.extend(texts(&typing.command(NEXT_PAGE)["view"]));
    let all = all_texts(&typing);
    let mut expected = all[..seen.len()].to_vec();
    expected.sort();
    seen.sort();
    assert_eq!(seen, expected);
    typing.command(ESCAPE);

    // 置顶：它成为第一条，也是空格上屏的那一条。
    let view = typing.keys("mafan")["view"].clone();
    let pinned = value(msime_client_pin_candidate(
        typing.handle,
        view["generation"].as_u64().unwrap(),
        view["candidates"][2]["id"]["index"].as_u64().unwrap() as usize,
    ));
    let top = texts(&pinned["view"]);
    assert_eq!(top[0], arranged[2]);
    assert_eq!(pinned["view"]["candidates"][0]["highlighted"], true);
    typing.command(ESCAPE);
    typing.keys("mafan");
    // 这一条若只盖住一部分拼音，空格把它确认进 phrase_prefix；盖住全部时直接上屏。
    let confirmed = typing.command(SPACE);
    let taken = confirmed["commit"]
        .as_str()
        .or_else(|| confirmed["view"]["phrase_prefix"].as_str());
    assert_eq!(taken, Some(arranged[2].as_str()));
    typing.command(ESCAPE);

    // 别的拼音不受影响；逐个取消后恢复原来的顺序。
    assert_eq!(
        texts(&typing.keys("mafa")["view"])[0],
        texts(&typing.view())[0]
    );
    typing.command(ESCAPE);
    for _ in 0..2 {
        let view = typing.keys("mafan")["view"].clone();
        let row = view["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row.get("fixed_position").is_some())
            .expect("a fixed row")
            .clone();
        value(msime_client_clear_candidate_position(
            typing.handle,
            view["generation"].as_u64().unwrap(),
            row["id"]["index"].as_u64().unwrap() as usize,
        ));
        typing.command(ESCAPE);
    }
    let restored = typing.keys("mafan")["view"].clone();
    assert!(restored["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row.get("fixed_position").is_none()));
    typing.command(ESCAPE);
}

/// 以词定字：上屏候选的首个或末个汉字并结束组字；先选过一段词时带上已确认的字；针对旧候选的请求被拒绝。
#[test]
fn select_edge_commits_one_character() {
    let Some(typing) = typing() else { return };
    let generation = |view: &Value| view["generation"].as_u64().unwrap();
    let old = typing.keys("zhuny")["view"].clone();
    let view = typing.character(b'i')["view"].clone();
    // 第一页上最靠后的一个词：身份是它在 librime 候选里的绝对下标，不一定是高亮项。
    let row = view["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|row| row["text"].as_str().unwrap().chars().count() >= 2)
        .expect("a word on the first page")
        .clone();
    let word = row["text"].as_str().unwrap().to_owned();
    let index = row["id"]["index"].as_u64().unwrap() as usize;

    let stale = reply(msime_client_select_edge(
        typing.handle,
        generation(&old),
        index,
        0,
    ));
    assert_eq!(stale["ok"], false, "{stale}");
    assert_eq!(typing.view()["editing_text"], "zhunyi");

    let first = value(msime_client_select_edge(
        typing.handle,
        generation(&view),
        index,
        0,
    ));
    assert_eq!(first["handled"], true);
    assert_eq!(first["commit"], word.chars().next().unwrap().to_string());
    assert!(idle(&first["view"]));

    let again = typing.keys("zhunyi")["view"].clone();
    assert_eq!(texts(&again), texts(&view), "以词定字不经学习，顺序不变");
    let last = value(msime_client_select_edge(
        typing.handle,
        generation(&again),
        index,
        1,
    ));
    assert_eq!(
        last["commit"],
        word.chars().next_back().unwrap().to_string()
    );
    assert!(idle(&last["view"]));

    // 先选过一段词：已确认的字和定下的字一起上屏。
    typing.keys("zenmegeshi");
    let all = value(msime_client_all_candidates(typing.handle));
    let row = all["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == "怎么")
        .expect("怎么 among the candidates")
        .clone();
    let held = value(msime_client_select_any_candidate(
        typing.handle,
        generation(&all),
        row["id"]["index"].as_u64().unwrap() as usize,
    ));
    let rest = texts(&held["view"])[0].clone();
    let edge = value(msime_client_select_edge(
        typing.handle,
        generation(&held["view"]),
        0,
        1,
    ));
    assert_eq!(
        edge["commit"],
        format!("怎么{}", rest.chars().next_back().unwrap())
    );
    assert!(idle(&edge["view"]));
}

/// 空闲时的小写 `v` 仍是原会话的计算与数字入口；`v` 后紧接字母时是拼音，连同 `v` 一起交给 librime。
#[test]
fn lowercase_v_opens_the_calculator() {
    let Some(typing) = typing() else { return };
    let entered = typing.character(b'v');
    assert_eq!(entered["handled"], true);
    assert_eq!(entered["view"]["local_mode"], "expression");
    assert!(entered["view"]["generation"].as_u64().unwrap() < RIME_GENERATION);
    let mut view = Value::Null;
    for byte in "12*3".bytes() {
        view = typing.character(byte)["view"].clone();
    }
    assert_eq!(view["preedit"], "v12*3");
    assert_eq!(texts(&view)[0], "36");
    assert_eq!(typing.command(SPACE)["commit"], "36");
    assert!(idle(&typing.view()));

    // 日期也从这里来。
    typing.character(b'v');
    for byte in "2026.11.4".bytes() {
        view = typing.character(byte)["view"].clone();
    }
    assert!(
        texts(&view).iter().any(|text| text == "2026年11月4日"),
        "{view}"
    );
    typing.command(ESCAPE);
    assert!(idle(&typing.view()));

    // `v` 后面直接跟字母：原会话的入口取消，两个字母都在 librime 的组字里。
    typing.character(b'v');
    let pinyin = typing.character(b'i');
    assert_eq!(pinyin["handled"], true);
    assert_eq!(pinyin["view"]["local_mode"], "none");
    assert_eq!(pinyin["view"]["editing_text"], "vi");
    assert!(pinyin["view"]["generation"].as_u64().unwrap() >= RIME_GENERATION);
    typing.command(ESCAPE);
    assert!(idle(&typing.view()));

    // 组字里的 v 是 ü，不进入口。
    let composing = typing.keys("lv");
    assert_eq!(composing["view"]["local_mode"], "none");
    assert_eq!(composing["view"]["editing_text"], "lv");
    typing.command(ESCAPE);
}

fn emojis(view: &Value) -> usize {
    view["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["source"] == EMOJI)
        .count()
}

/// 内联 Emoji：主推的那个投影在第 3 位，首位仍是中文，空格上屏的还是首选。Emoji 行不是 librime 的候选，
/// 数字键、点选或把高亮移上去再按空格都上屏它并结束组字；置顶、以词定字对它不起作用。
#[test]
fn inline_emoji_is_projected_to_the_third_seat() {
    let Some(typing) = typing() else { return };
    let generation = |view: &Value| view["generation"].as_u64().unwrap();
    let view = typing.keys("nihao")["view"].clone();
    assert_eq!(emojis(&view), 1);
    assert_eq!(view["candidates"][0]["text"], "你好");
    assert_eq!(view["candidates"][0]["highlighted"], true);
    assert_eq!(view["candidates"][2]["text"], "👋");
    assert_eq!(view["candidates"][2]["source"], EMOJI);
    assert_eq!(view["candidates"][2]["highlighted"], false);
    assert_eq!(typing.command(SPACE)["commit"], "你好");

    typing.keys("nihao");
    let picked = typing.character(b'3');
    assert_eq!(picked["commit"], "👋");
    assert_eq!(picked["commit_context"]["typing_statistics"], false);
    assert!(idle(&picked["view"]));

    // 高亮可以移到 Emoji 行上，这时空格上屏它；再往后是 librime 的下一条候选。
    typing.keys("nihao");
    typing.command(NEXT_CANDIDATE);
    let on_emoji = typing.command(NEXT_CANDIDATE)["view"].clone();
    let highlighted: Vec<bool> = on_emoji["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["highlighted"] == true)
        .collect();
    assert_eq!(highlighted, [false, false, true, false, false, false]);
    // 删除附加行没有改动词库或候选，已移动的高亮也应留在原位。
    let ignored = value(msime_client_remove_candidate(
        typing.handle,
        generation(&on_emoji),
        on_emoji["candidates"][2]["id"]["index"].as_u64().unwrap() as usize,
    ));
    assert_eq!(texts(&ignored["view"]), texts(&on_emoji));
    assert_eq!(ignored["view"]["candidates"][2]["highlighted"], true);
    let past = typing.command(NEXT_CANDIDATE)["view"].clone();
    assert_eq!(past["candidates"][3]["highlighted"], true);
    assert_eq!(past["candidates"][3]["id"]["index"], 2);
    typing.command(PREVIOUS_CANDIDATE);
    assert_eq!(typing.command(SPACE)["commit"], "👋");

    // 置顶、以词定字对 Emoji 行不起作用；按身份选择把它上屏，针对旧视图的身份被拒绝。
    let old = typing.keys("nihao")["view"].clone();
    let emoji = old["candidates"][2]["id"]["index"].as_u64().unwrap() as usize;
    let pinned = value(msime_client_pin_candidate(
        typing.handle,
        generation(&old),
        emoji,
    ));
    assert_eq!(pinned["handled"], true);
    assert_eq!(texts(&pinned["view"]), texts(&old));
    let edge = value(msime_client_select_edge(
        typing.handle,
        generation(&pinned["view"]),
        emoji,
        0,
    ));
    assert!(edge["commit"].is_null());
    assert_eq!(edge["view"]["editing_text"], "nihao");
    let stale = reply(msime_client_select(typing.handle, generation(&old), emoji));
    assert_eq!(stale["ok"], false, "{stale}");
    let selected = value(msime_client_select(
        typing.handle,
        generation(&edge["view"]),
        emoji,
    ));
    assert_eq!(selected["commit"], "👋");
    assert!(idle(&selected["view"]));

    // 固定排位优先：第 3 位被固定时 Emoji 让到后面最近的空位。
    let view = typing.keys("nihao")["view"].clone();
    let third = view["candidates"][3]["text"].as_str().unwrap().to_owned();
    let fixed = value(msime_client_fix_candidate_position(
        typing.handle,
        generation(&view),
        view["candidates"][3]["id"]["index"].as_u64().unwrap() as usize,
        3,
    ))["view"]
        .clone();
    assert_eq!(fixed["candidates"][2]["text"], third.as_str());
    assert_eq!(fixed["candidates"][2]["fixed_position"], 3);
    assert_eq!(fixed["candidates"][3]["source"], EMOJI);
    value(msime_client_clear_candidate_position(
        typing.handle,
        generation(&fixed),
        fixed["candidates"][2]["id"]["index"].as_u64().unwrap() as usize,
    ));
    typing.command(ESCAPE);
}

/// 同词的备选 Emoji 放在第 2 页开头，选过的备选下次成为主推；翻页不重不漏。
/// Emoji 只锚在盖住整段输入的候选上：前缀候选（`xiaogouhenkeai` 里的「小狗」）不带。
#[test]
fn inline_emoji_alternates_follow_the_preference() {
    let Some(typing) = typing() else { return };
    let first = typing.keys("yijiaren")["view"].clone();
    assert_eq!(first["candidates"][2]["source"], EMOJI);
    let primary = first["candidates"][2]["text"].as_str().unwrap().to_owned();
    let second = typing.command(NEXT_PAGE)["view"].clone();
    assert_eq!(second["page"], 1);
    assert_eq!(emojis(&second), 2);
    assert_eq!(second["candidates"][0]["source"], EMOJI);
    assert_eq!(second["candidates"][0]["highlighted"], true);
    let alternate = second["candidates"][0]["text"].as_str().unwrap().to_owned();
    assert_ne!(alternate, primary);
    let mut pages = texts(&first);
    pages.extend(texts(&second));
    assert_eq!(pages, all_texts(&typing)[..pages.len()]);
    assert_eq!(texts(&typing.command(PREVIOUS_PAGE)["view"]), texts(&first));
    typing.command(NEXT_PAGE);

    // 高亮在第 2 页的第一格（备选 Emoji）上：空格上屏它，下次它就是主推。
    assert_eq!(typing.command(SPACE)["commit"], alternate.as_str());
    let again = typing.keys("yijiaren")["view"].clone();
    assert_eq!(again["candidates"][2]["text"], alternate.as_str());
    typing.command(ESCAPE);

    let partial = typing.keys("xiaogouhenkeai")["view"].clone();
    assert_eq!(partial["candidates"][1]["text"], "小狗");
    assert_eq!(emojis(&partial), 0, "{partial}");
    typing.command(ESCAPE);
}

/// 字形筛选里、光标不在末尾时没有 Emoji；偏好里关掉内联 Emoji 的会话不投影。
#[test]
fn inline_emoji_respects_the_filter_the_caret_and_the_switch() {
    let Some(typing) = typing() else { return };
    assert_eq!(emojis(&typing.keys("nihao")["view"]), 1);
    let filtering = typing.character(TAB)["view"].clone();
    assert_eq!(emojis(&filtering), 0);
    assert_eq!(filtering["candidates"][2]["id"]["index"], 2);
    assert_eq!(emojis(&typing.command(BACKSPACE)["view"]), 1);
    assert_eq!(emojis(&typing.command(MOVE_LEFT)["view"]), 0);
    typing.command(ESCAPE);

    let resources =
        SESSIONS.with(|sessions| sessions.borrow()[&typing.handle].options.resources.clone());
    let user = USER.get().and_then(Option::as_ref).unwrap();
    let state = tempfile::tempdir().unwrap();
    let request = json!({"resources": resources, "state_root": state.path(), "edition": "shurufa"})
        .to_string();
    // SAFETY: UTF-8 缓冲区在同步调用期间有效。
    let mut options = value(unsafe { msime_client_prepare_host(request.as_ptr(), request.len()) });
    options["rime"] = rime_options(user.path());
    options["preferences"]["mixed_input"]["emoji"] = json!(false);
    let document = options.to_string();
    // SAFETY: 同上。
    let created = value(unsafe { msime_client_create(document.as_ptr(), document.len()) });
    let handle = created["session"].as_u64().unwrap();
    value(msime_client_focus(handle, true));
    let mut view = Value::Null;
    for byte in *b"nihao" {
        view = value(msime_client_character(handle, byte, false))["view"].clone();
    }
    assert!(view["generation"].as_u64().unwrap() >= RIME_GENERATION);
    assert_eq!(view["candidates"][0]["text"], "你好");
    assert_eq!(emojis(&view), 0);
    reply(msime_client_destroy(handle));
}

/// 第一页上的英文行：（位置，文字，是否高亮）。
fn english_rows(view: &Value) -> Vec<(usize, String, bool)> {
    view["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, row)| row["source"] == ENGLISH)
        .map(|(position, row)| {
            (
                position,
                row["text"].as_str().unwrap().to_owned(),
                row["highlighted"] == true,
            )
        })
        .collect()
}

/// 英文单词补全的词和位置与原有内核是同一份规则：同一批输入在两条路径上，第一页的英文行逐条相同
/// （中文候选来自不同的内核，不比）。
#[test]
fn english_words_follow_the_original_placement() {
    let Some(typing) = typing() else { return };
    let resources =
        SESSIONS.with(|sessions| sessions.borrow()[&typing.handle].options.resources.clone());
    let state = tempfile::tempdir().unwrap();
    let request = json!({"resources": resources, "state_root": state.path(), "edition": "shurufa"})
        .to_string();
    // SAFETY: UTF-8 缓冲区在同步调用期间有效。
    let options = value(unsafe { msime_client_prepare_host(request.as_ptr(), request.len()) });
    let document = options.to_string();
    // SAFETY: 同上。
    let created = value(unsafe { msime_client_create(document.as_ptr(), document.len()) });
    let original = created["session"].as_u64().unwrap();
    value(msime_client_focus(original, true));
    let mut with_english = 0;
    for input in [
        "github", "githu", "women", "docker", "hello", "app", "ok", "upda", "nice", "feature",
        "ni", "nihao", "ta", "tamen", "shijie", "panda", "bug", "iphone",
    ] {
        let rime = typing.keys(input)["view"].clone();
        typing.command(ESCAPE);
        let mut view = Value::Null;
        for byte in input.bytes() {
            view = value(msime_client_character(original, byte, false))["view"].clone();
        }
        value(msime_client_command(original, ESCAPE));
        assert!(rime["generation"].as_u64().unwrap() >= RIME_GENERATION);
        assert!(view["generation"].as_u64().unwrap() < RIME_GENERATION);
        assert_eq!(english_rows(&rime), english_rows(&view), "{input}");
        with_english += usize::from(!english_rows(&rime).is_empty());
    }
    assert!(with_english >= 10, "{with_english}");
    reply(msime_client_destroy(original));
}

/// 输入拆不成拼音、又正好是个英文词：它占首位，空格上屏的就是它；宿主在焦点离开前替用户收尾时也是它。
#[test]
fn english_word_leads_when_the_input_is_not_pinyin() {
    let Some(typing) = typing() else { return };
    let view = typing.keys("github")["view"].clone();
    assert_eq!(english_rows(&view), [(0, "GitHub".to_owned(), true)]);
    assert_eq!(view["editing_text"], "github");
    assert_eq!(typing.view(), view, "读视图不改变视图");
    let committed = typing.command(SPACE);
    assert_eq!(committed["commit"], "GitHub");
    assert_eq!(committed["commit_context"]["typing_statistics"], true);
    assert!(idle(&committed["view"]));

    // 还差一个字母时它只是第 2 位的补全，空格上屏的仍是 librime 的首选。
    let partial = typing.keys("githu")["view"].clone();
    assert_eq!(english_rows(&partial), [(1, "GitHub".to_owned(), false)]);
    assert_eq!(partial["candidates"][0]["highlighted"], true);
    let led = typing.character(b'b')["view"].clone();
    assert_eq!(english_rows(&led), [(0, "GitHub".to_owned(), true)]);

    // 20 是「焦点即将离开，宿主替用户结束组字」（`MSIME_FINISH_ON_FOCUS_LOSS`）：上屏的是高亮的英文词。
    let finished = typing.command(20);
    assert_eq!(finished["commit"], "GitHub", "{finished}");
    assert!(idle(&finished["view"]));
    // 直接失焦则与中文组字一样丢弃，不上屏。
    typing.keys("github");
    let blurred = value(msime_client_focus(typing.handle, false));
    assert!(blurred["commit"].is_null(), "{blurred}");
    value(msime_client_focus(typing.handle, true));
    assert!(idle(&typing.view()));
}

/// 输入本身是拼音时英文从第 2 位起，首选不变；英文行按身份点选、按数字或把高亮移上去上屏，
/// 字形筛选里没有它，固定排位优先于它，翻页不重不漏，选词位置按显示出来的位置算。
#[test]
fn english_rows_sit_after_the_first_candidate() {
    let Some(typing) = typing() else { return };
    let generation = |view: &Value| view["generation"].as_u64().unwrap();
    let view = typing.keys("women")["view"].clone();
    let english: Vec<String> = english_rows(&view)
        .into_iter()
        .map(|(_, text, _)| text)
        .collect();
    assert_eq!(english, ["women", "womens", "womenfolk"]);
    assert_eq!(view["candidates"][0]["text"], "我们");
    assert_eq!(view["candidates"][0]["highlighted"], true);
    assert_eq!(view["candidates"][4]["id"]["index"], 1);
    let positions = SESSIONS.with(|sessions| {
        let sessions = sessions.borrow();
        let rime = sessions[&typing.handle].rime.as_ref().unwrap();
        let english = view["candidates"][1]["id"]["index"].as_u64().unwrap() as usize;
        [0, 1, english].map(|index| rime.display_position(index, 6))
    });
    assert_eq!(positions, [Some(1), Some(5), Some(2)]);

    let mut pages = texts(&view);
    pages.extend(texts(&typing.command(NEXT_PAGE)["view"]));
    assert_eq!(pages, all_texts(&typing)[..pages.len()]);
    assert_eq!(texts(&typing.command(PREVIOUS_PAGE)["view"]), texts(&view));
    assert_eq!(typing.command(SPACE)["commit"], "我们");

    typing.keys("women");
    assert_eq!(typing.character(b'2')["commit"], "women");
    typing.keys("women");
    let moved = typing.command(NEXT_CANDIDATE)["view"].clone();
    assert_eq!(moved["candidates"][1]["highlighted"], true);
    assert_eq!(moved["candidates"][0]["highlighted"], false);
    assert_eq!(typing.command(SPACE)["commit"], "women");

    // 按身份点选；针对旧视图的身份被拒绝；置顶对英文行不起作用。
    let old = typing.keys("wome")["view"].clone();
    let view = typing.character(b'n')["view"].clone();
    let row = view["candidates"][2].clone();
    let index = row["id"]["index"].as_u64().unwrap() as usize;
    assert_eq!(row["source"], ENGLISH);
    let stale = reply(msime_client_select(typing.handle, generation(&old), index));
    assert_eq!(stale["ok"], false, "{stale}");
    let pinned = value(msime_client_pin_candidate(
        typing.handle,
        generation(&view),
        index,
    ));
    assert_eq!(texts(&pinned["view"]), texts(&view));
    let selected = value(msime_client_select(
        typing.handle,
        generation(&pinned["view"]),
        index,
    ));
    assert_eq!(selected["commit"], row["text"]);
    assert!(idle(&selected["view"]));

    // 字形筛选里没有英文行；退出后回来。
    let view = typing.keys("women")["view"].clone();
    assert!(english_rows(&typing.character(TAB)["view"]).is_empty());
    assert_eq!(english_rows(&typing.command(BACKSPACE)["view"]).len(), 3);
    // 固定排位优先：把一条中文候选固定到第 2 位，英文行顺延。
    let chinese = view["candidates"][4].clone();
    let fixed = value(msime_client_fix_candidate_position(
        typing.handle,
        generation(&typing.view()),
        chinese["id"]["index"].as_u64().unwrap() as usize,
        2,
    ))["view"]
        .clone();
    assert_eq!(fixed["candidates"][1]["text"], chinese["text"]);
    assert_eq!(fixed["candidates"][1]["fixed_position"], 2);
    assert_eq!(
        english_rows(&fixed)
            .into_iter()
            .map(|(position, _, _)| position)
            .collect::<Vec<_>>(),
        [2, 3, 4]
    );
    value(msime_client_clear_candidate_position(
        typing.handle,
        generation(&fixed),
        fixed["candidates"][1]["id"]["index"].as_u64().unwrap() as usize,
    ));
    typing.command(ESCAPE);
}

/// 还只是一串小写字母的组字里来了大写字母：这是在打带大写的英文，整串交回原会话继续组字，
/// 和开关关着时一样（`macOS`、`iPhone` 原样上屏），不会把中文候选连同大写字母上屏。
#[test]
fn a_capital_letter_moves_the_letters_to_the_original_session() {
    let Some(typing) = typing() else { return };
    for word in ["macOS", "iPhone", "gitHub"] {
        let mut last = Value::Null;
        for byte in word.bytes() {
            last = typing.character(byte);
            assert_eq!(last["handled"], true, "{word}: {last}");
            assert!(last["commit"].is_null(), "{word}: {last}");
        }
        assert_eq!(last["view"]["editing_text"], word);
        assert!(last["view"]["generation"].as_u64().unwrap() < RIME_GENERATION);
        assert_eq!(texts(&last["view"])[0], word);
        assert_eq!(typing.command(SPACE)["commit"], word);
        assert!(idle(&typing.view()));
    }
    // 之后的小写字母照常归 librime。
    let pinyin = typing.keys("ni")["view"].clone();
    assert!(pinyin["generation"].as_u64().unwrap() >= RIME_GENERATION);
    typing.command(ESCAPE);
}

/// 分段选出来再上屏的词记作造出来的词，并出现在语音词表的聚合里（拼音按字切好）；一次选中的整词不记；
/// 把它从候选里删掉时一并不再给语音用。
#[test]
fn made_words_reach_the_voice_vocabulary() {
    let Some(typing) = typing() else { return };
    let user = USER
        .get()
        .and_then(Option::as_ref)
        .unwrap()
        .path()
        .join("user");
    let made = |word: &str| crate::rime_words::store(&user).get(word).cloned();

    // 一次选中的整词不是造出来的。
    typing.keys("yexiao");
    let whole = typing.command(SPACE)["commit"].as_str().unwrap().to_owned();
    assert_eq!(made(&whole), None);

    // 先选「天气」，再接受剩下那段的首选：整段是分段选出来的。
    let compose = || {
        typing.keys("tianqihenhao");
        let all = value(msime_client_all_candidates(typing.handle));
        let row = all["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["text"] == "天气")
            .expect("天气 among the candidates")
            .clone();
        value(msime_client_select_any_candidate(
            typing.handle,
            all["generation"].as_u64().unwrap(),
            row["id"]["index"].as_u64().unwrap() as usize,
        ));
        typing.command(SPACE)["commit"].as_str().unwrap().to_owned()
    };
    let word = compose();
    assert!(
        word.starts_with("天气") && word.chars().count() == 4,
        "{word}"
    );
    let first = made(&word).expect("the composed word is recorded");
    assert_eq!(first.input, "tianqihenhao");
    let state = tempfile::tempdir().unwrap();
    let resources =
        SESSIONS.with(|sessions| sessions.borrow()[&typing.handle].options.resources.clone());
    let prepare = json!({"resources": resources, "state_root": state.path(), "edition": "shurufa"})
        .to_string();
    // SAFETY: UTF-8 缓冲区在同步调用期间有效。
    let options = value(unsafe { msime_client_prepare_host(prepare.as_ptr(), prepare.len()) });
    let vocabulary = |options: &Value| {
        let request = json!({"options": options}).to_string();
        // SAFETY: 同上。
        value(unsafe { msime_client_voice_vocabulary(request.as_ptr(), request.len()) })
    };
    if first.count < 2 {
        assert!(!vocabulary(&options)["terms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|term| term["canonical"] == word.as_str()));
    }
    assert_eq!(compose(), word);
    assert_eq!(made(&word).unwrap().count, first.count + 1);

    // 语音词表的聚合里有它，拼音一字一个音节，来源为 dictionary。
    let listed = vocabulary(&options);
    let term = listed["terms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|term| term["canonical"] == word.as_str())
        .expect("the made word among the voice terms")
        .clone();
    assert_eq!(term["pinyin"], "tian qi hen hao");
    assert_eq!(term["source"], "dictionary");
    assert_eq!(term["weight"], 10_000 + made(&word).unwrap().count as i64);

    // 从候选里删掉它：librime 忘掉这个词，语音词表里也没有了。
    typing.keys("tianqihenhao");
    let all = value(msime_client_all_candidates(typing.handle));
    let row = all["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == word.as_str())
        .expect("the learned word among the candidates")
        .clone();
    value(msime_client_remove_candidate(
        typing.handle,
        all["generation"].as_u64().unwrap(),
        row["id"]["index"].as_u64().unwrap() as usize,
    ));
    typing.command(ESCAPE);
    assert_eq!(made(&word), None);
    assert!(!vocabulary(&options)["terms"]
        .as_array()
        .unwrap()
        .iter()
        .any(|term| term["canonical"] == word.as_str()));
}
