//! 把拼音组字交给 librime 的会话路径（`HostOptions::rime` 给出时启用）。
//!
//! 组字、候选、高亮、选择、上屏与学习全部在 librime 里；这里只把 [`Action`] 翻译成 librime 调用，
//! 再把它的状态映射成宿主已有的 [`View`]。每个动作都是同步的：返回的视图就是最终结果，没有后台
//! 结果会在之后改写它。本层不保存候选状态，页码由 librime 的高亮下标和宿主的页大小推导。
//!
//! 哪些动作归 librime、哪些仍归原会话，由 `HostSession::route` 决定；这里只处理归 librime 的那部分。
//! 决策见 `.agents/notes/proposed/architecture/2026-11-29-librime-input-core.md`。

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use msime_engine::host::Command;
use msime_input_runtime::{
    Action, Candidate, CandidateId, CandidateSnapshot, OutputContext, RuntimeError, Transition,
    View, MAX_CANDIDATE_PAGE_SIZE,
};
use serde::{Deserialize, Serialize};
use shurufa_rime_core::{keys, Directories, Rime, Session};

/// 选项文档里的 `rime` 对象。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RimeOptions {
    /// `librime.1.dylib` 的绝对路径。
    pub library: String,
    pub shared_data: String,
    pub user_data: String,
    pub log: String,
    pub schema: String,
}

/// 组字时仍交给 librime 的标点键：方案里可以手动键入的音节分隔符（`speller/delimiter` 的第二位）。
/// 与原会话一样不列进 `spelling_symbols`，宿主照旧经标点入口送来。
pub(crate) const COMPOSITION_SYMBOLS: &str = "'";

/// librime 视图的代次起点。原会话的代次从小数往上数，两者不会相等，宿主比较代次时不会把
/// 两个内核的视图当成同一个。
const GENERATION_BASE: u64 = 1 << 40;

/// 展开网格一次复制的候选上限。
const ALL_CANDIDATES_LIMIT: usize = 512;

/// 「最后一条候选」用的下标：librime 把越界的高亮落在最后一条上。
const LAST_CANDIDATE: usize = 1 << 20;

static RIME: OnceLock<Result<Arc<Rime>, String>> = OnceLock::new();

/// 准备 librime 的用户目录：建好目录，并让其中的语法模型指向已安装的资源包。
///
/// 方案按 `grammar/language` 在用户目录里找 `<language>.gram`。`grammar` 是已安装的万象语法模型文件，
/// 没装时为 `None`：这时方案照常工作，只是整句不带搭配分。这里只维护自己建的符号链接，
/// 用户目录里同名的普通文件不动。
pub(crate) fn prepare_user_data(
    options: &RimeOptions,
    grammar: Option<&Path>,
) -> Result<(), String> {
    let user = Path::new(&options.user_data);
    for directory in [user, Path::new(&options.log)] {
        std::fs::create_dir_all(directory)
            .map_err(|error| format!("cannot create {}: {error}", directory.display()))?;
    }
    let Some((grammar, name)) = grammar.and_then(|path| Some((path, path.file_name()?))) else {
        return Ok(());
    };
    let link = user.join(name);
    match std::fs::symlink_metadata(&link) {
        Ok(existing) if !existing.file_type().is_symlink() => return Ok(()),
        Ok(_) if std::fs::read_link(&link).is_ok_and(|target| target == grammar) => return Ok(()),
        Ok(_) => std::fs::remove_file(&link)
            .map_err(|error| format!("cannot replace {}: {error}", link.display()))?,
        Err(_) => {}
    }
    std::os::unix::fs::symlink(grammar, &link)
        .map_err(|error| format!("cannot link {}: {error}", link.display()))
}

/// 一个会话的 librime 打字状态。
pub(crate) struct RimeTyping {
    session: Session,
    /// 每次动作之后加一；宿主据此丢弃针对旧候选的选择。
    generation: u64,
}

impl RimeTyping {
    /// 首次调用时启动进程里唯一的 librime，之后的会话共用它；路径以第一次给出的为准。
    pub(crate) fn create(options: &RimeOptions) -> Result<Self, String> {
        let rime = RIME
            .get_or_init(|| {
                Rime::start(&Directories {
                    library: PathBuf::from(&options.library),
                    shared_data: PathBuf::from(&options.shared_data),
                    user_data: PathBuf::from(&options.user_data),
                    log: PathBuf::from(&options.log),
                })
                .map_err(|error| error.to_string())
            })
            .clone()?;
        let session = rime
            .create_session(&options.schema)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            session,
            generation: GENERATION_BASE,
        })
    }

    pub(crate) fn is_composing(&self) -> bool {
        self.session.status().is_composing
    }

    fn rows(&self, session: u64, start: usize, limit: usize, highlighted: usize) -> Vec<Candidate> {
        let generation = self.generation;
        self.session
            .candidates(start, limit)
            .into_iter()
            .enumerate()
            .map(|(offset, candidate)| Candidate {
                id: CandidateId {
                    session,
                    generation,
                    index: start + offset,
                },
                text: candidate.text,
                code: String::new(),
                annotation: candidate.comment,
                source: 0,
                corrected: false,
                highlighted: start + offset == highlighted,
                fixed_position: None,
                translation_reserved: false,
                translation: None,
                translation_runs: Vec::new(),
            })
            .collect()
    }

    /// 以 `base`（原会话的空闲视图，带着标点、全半角、焦点、页大小等宿主状态）为底，填入 librime 的组字
    /// 与高亮所在的那一页。librime 没有组字时原样返回 `base`。
    pub(crate) fn view(&self, mut base: View) -> View {
        if !self.is_composing() {
            return base;
        }
        let context = self.session.context();
        let input = self.session.input();
        // 组字区 = 已确认的字 + 高亮候选对应的拼写（音节间有自动分隔的空格）+ 候选没盖到的原始输入。
        let confirmed = if context.preedit.is_char_boundary(context.selection.start) {
            context.selection.start
        } else {
            0
        };
        let (prefix, rest) = context.preedit.split_at(confirmed);
        // 去掉自动分隔的空格，剩下的字节数就是尚未确认的原始输入长度。
        let pending = rest.bytes().filter(|byte| *byte != b' ').count();
        let editing = input
            .get(input.len().saturating_sub(pending)..)
            .unwrap_or(&input);
        let consumed = input.len() - editing.len();
        let page_size = base.page_size.max(1);
        let page = context.highlighted / page_size;
        // 多读一条，用来判断后面还有没有下一页。
        let mut candidates = self.rows(
            base.session,
            page * page_size,
            page_size + 1,
            context.highlighted,
        );
        let more = candidates.len() > page_size;
        candidates.truncate(page_size);

        base.prediction = false;
        base.local_mode = "none".to_owned();
        base.spelling_symbols.clear();
        base.dedicated_english = false;
        base.generation = self.generation;
        base.phrase_prefix = prefix.to_owned();
        // librime 用空格显示自动切分的音节边界；宿主一直显示的是 `'`，照旧。
        base.preedit = rest.replace(' ', "'");
        // `reading` 只给日文、韩文方案用（宿主见到它非空会拿它当组字文本），拼音留空。
        base.reading.clear();
        base.display_reading.clear();
        base.caret_position = self
            .session
            .caret()
            .saturating_sub(consumed)
            .min(editing.len());
        base.editing_text = editing.to_owned();
        base.conversion.clear();
        base.conversion_focus_start = 0;
        base.conversion_focus_end = 0;
        base.caret_edit_suffix = false;
        base.caret_edit_prefix.clear();
        base.provisional = false;
        base.page = page;
        // librime 不给总页数，只知道后面还有没有：有就多报一页。
        base.page_count = if candidates.is_empty() {
            0
        } else {
            page + 1 + usize::from(more)
        };
        base.candidates = candidates;
        base
    }

    /// 展开网格用的整代候选（至多 [`ALL_CANDIDATES_LIMIT`] 条），下标与视图里的候选一致。
    pub(crate) fn all_candidates(&self, session: u64) -> CandidateSnapshot {
        let context = self.session.context();
        CandidateSnapshot {
            session,
            generation: self.generation,
            preedit: context.preedit,
            reading: String::new(),
            candidates: self.rows(session, 0, ALL_CANDIDATES_LIMIT, context.highlighted),
        }
    }

    /// 结束组字：确认当前高亮的候选，剩余部分逐段取默认候选，直到全部上屏。返回上屏文本。
    pub(crate) fn finish(&mut self) -> Option<String> {
        let mut commit: Option<String> = None;
        let mut take = |session: &Session| {
            if let Some(text) = session.take_commit() {
                commit.get_or_insert_with(String::new).push_str(&text);
            }
        };
        // 每次确认至少消耗一个输入字符，轮数不会超过输入长度。
        for _ in 0..self.session.input().len() {
            if !self.is_composing() || !self.session.process_key(keys::SPACE, 0) {
                break;
            }
            take(&self.session);
        }
        if self.is_composing() {
            self.session.commit_composition();
            take(&self.session);
        }
        self.generation += 1;
        commit
    }

    /// 丢弃组字，不上屏。
    pub(crate) fn discard(&mut self) {
        self.session.clear();
        self.generation += 1;
    }

    fn key(&self, code: u32) -> bool {
        self.session.process_key(code, 0)
    }

    fn stale(&self, id: &CandidateId, session: u64) -> bool {
        id.session != session || id.generation != self.generation
    }

    /// 把高亮移到 `index`；没有这条候选时不动。总是算作已处理。
    fn highlight_existing(&self, index: usize) -> bool {
        if !self.session.candidates(index, 1).is_empty() {
            self.session.highlight(index);
        }
        true
    }

    /// 执行一个归 librime 的动作。`base` 的用途同 [`RimeTyping::view`]。针对旧候选的选择按原会话的
    /// 约定报 [`RuntimeError::StaleCandidate`]，不作用在新的候选上。
    pub(crate) fn dispatch(&mut self, action: Action, base: View) -> Result<Transition, String> {
        let stale = || Err(RuntimeError::StaleCandidate.to_string());
        let page_size = base.page_size.max(1);
        let highlighted = self.session.context().highlighted;
        let page_start = highlighted / page_size * page_size;
        let mut finished = None;
        // librime 没处理、却要接在本次上屏文本后面的那个键。
        let mut literal = None;
        let handled = match action {
            // 数字键选当前页的候选，与原会话一致；宿主通常自己把数字换成选择，这里兜住直接送来的情况。
            Action::Character { value, .. } if value.is_ascii_digit() && self.is_composing() => {
                let slot = match value {
                    b'1'..=b'9' => Some(usize::from(value - b'1')),
                    _ if page_size >= usize::from(MAX_CANDIDATE_PAGE_SIZE) => Some(9),
                    _ => None,
                };
                if let Some(slot) = slot.filter(|slot| *slot < page_size) {
                    self.session.select(page_start + slot);
                }
                true
            }
            Action::Character { value, shift } => {
                let handled = self
                    .session
                    .process_key(u32::from(value), if shift { keys::SHIFT_MASK } else { 0 });
                if !handled {
                    literal = Some(char::from(value));
                }
                handled
            }
            Action::Punctuation(value) | Action::PunctuationAscii(value) => {
                self.key(u32::from(value))
            }
            Action::Command(command) => match command {
                Command::Backspace => self.key(keys::BACKSPACE),
                Command::CommitCandidate => self.key(keys::SPACE),
                Command::CommitRaw | Command::CommitRawWithoutLearning | Command::CommitReading => {
                    self.key(keys::RETURN)
                }
                Command::Cancel => {
                    let composing = self.is_composing();
                    self.session.clear();
                    composing
                }
                Command::MoveLeft | Command::ConversionLeft => self.key(keys::LEFT),
                Command::MoveRight | Command::ConversionRight => self.key(keys::RIGHT),
                Command::MoveHome => self.key(keys::HOME),
                Command::MoveEnd => self.key(keys::END),
                Command::DeleteForward => self.key(keys::DELETE),
                Command::CycleKanaVariant | Command::ConvertHanja => false,
            },
            Action::SelectHighlighted => self.key(keys::SPACE),
            Action::Finish | Action::FinishOnFocusLoss => {
                let composing = self.is_composing();
                finished = self.finish();
                composing
            }
            Action::NextPage => self.highlight_existing(page_start + page_size),
            Action::PreviousPage => {
                self.session.highlight(page_start.saturating_sub(page_size));
                true
            }
            Action::NextCandidate => self.highlight_existing(highlighted + 1),
            Action::PreviousCandidate => {
                self.session.highlight(highlighted.saturating_sub(1));
                true
            }
            // Home 键：高亮已在第一条时把光标移到组字开头，否则回到第一条候选，与原会话一致。
            Action::FirstCandidateOrHome if highlighted == 0 => self.key(keys::HOME),
            Action::FirstCandidate | Action::FirstCandidateOrHome => {
                self.session.highlight(0);
                true
            }
            Action::LastCandidate => {
                self.session.highlight(LAST_CANDIDATE);
                true
            }
            Action::SegmentBackspace => self
                .session
                .process_key(keys::BACKSPACE, keys::CONTROL_MASK),
            Action::SegmentMoveLeft => self.session.process_key(keys::LEFT, keys::CONTROL_MASK),
            Action::SegmentMoveRight => self.session.process_key(keys::RIGHT, keys::CONTROL_MASK),
            Action::Select(id) | Action::SelectAnyCandidate(id) => {
                if self.stale(&id, base.session) || !self.session.select(id.index) {
                    return stale();
                }
                true
            }
            Action::RemoveCandidate(id) => {
                if self.stale(&id, base.session) || !self.session.delete(id.index) {
                    return stale();
                }
                true
            }
            // 以词定字、置顶与固定排位尚未在 librime 路径上实现：核对身份后吞掉动作，不改变任何状态。
            Action::SelectEdge(id, _)
            | Action::PinCandidate(id)
            | Action::FixCandidatePosition(id, _)
            | Action::ClearCandidatePosition(id) => {
                if self.stale(&id, base.session) {
                    return stale();
                }
                true
            }
            Action::ResetCache => true,
        };
        let mut commit = finished.or_else(|| self.session.take_commit());
        let mut handled = handled;
        // librime 上屏了组字却没有处理这个键（不属于拼写的字符）：把键本身接在上屏文本后面，
        // 宿主按一次上屏处理，顺序不会乱。
        if let (Some(text), Some(character)) = (commit.as_mut(), literal) {
            text.push(character);
            handled = true;
        }
        self.generation += 1;
        let commit_context = commit.as_ref().map(|_| OutputContext {
            scheme: base.scheme,
            local_mode: "none".to_owned(),
            script_conversion: base.script_conversion,
            typing_statistics: true,
        });
        Ok(Transition {
            handled,
            commit,
            commit_context,
            diagnostic: None,
            view: self.view(base),
        })
    }
}
