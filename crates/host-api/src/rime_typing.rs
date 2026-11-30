//! 把拼音组字交给 librime 的会话路径（`HostOptions::rime` 给出时启用）。
//!
//! 组字、候选、高亮、选择、上屏与学习全部在 librime 里；这里只把 [`Action`] 翻译成 librime 调用，
//! 再把它的状态映射成宿主已有的 [`View`]。每个动作都是同步的：返回的视图就是最终结果，没有后台
//! 结果会在之后改写它。本层不保存候选状态，页码由 librime 的高亮下标和宿主的页大小推导。
//!
//! 哪些动作归 librime、哪些仍归原会话，由 `HostSession::route` 决定；这里只处理归 librime 的那部分。
//! 决策见 `.agents/notes/proposed/architecture/2026-11-29-librime-input-core.md`。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use msime_engine::glyph_filter::{GlyphDictionary, GlyphMatcher};
use msime_engine::host::Command;
use msime_input_runtime::{
    Action, Candidate, CandidateId, CandidateSnapshot, OutputContext, RuntimeError, Transition,
    View, MAX_CANDIDATE_PAGE_SIZE,
};
use serde::{Deserialize, Serialize};
use shurufa_rime_core::{keys, Directories, Rime, Session};

use crate::rime_positions::{self, Slots};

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

/// 固定排位只在前这么多条候选里找被固定的文本；这之后显示位置与 librime 的下标相同。
const ARRANGE_SCAN: usize = 512;

/// 字形筛选时至多扫过的 librime 候选条数。
const FILTER_SCAN_LIMIT: usize = 4096;

/// 预编辑里筛选码前的分隔，与原会话一致：按 Tab 后还没打码时也看得出在筛选。
const FILTER_MARK: char = '｜';

/// 筛选码上限，与原会话一致；超过部分吞掉。
const FILTER_CODE_LIMIT: usize = 64;

static RIME: OnceLock<Result<Arc<Rime>, String>> = OnceLock::new();

/// Tab 字形筛选（笔画与部件，规则见 `msime_engine::glyph_filter`）：盖在 librime 候选上的一层过滤。
/// 候选、高亮、选择与学习仍在 librime 里，这里只记筛选码和它属于哪一段组字；
/// 筛选期间 librime 的高亮始终落在合码的候选上，所以空格上屏的就是筛出来的那一条。
struct GlyphFilter {
    /// 进入筛选时的原始输入与已确认的字；任何一样变了，筛选就不再属于眼下的组字。
    input: String,
    confirmed: String,
    /// 打过的筛选码，小写字母。
    code: String,
    /// 码不为空时的匹配器。
    matcher: Option<GlyphMatcher>,
}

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
    filter: Option<GlyphFilter>,
    /// 笔画词库，第一次进入字形筛选时打开。
    glyphs: Option<GlyphDictionary>,
    /// librime 的用户目录，固定排位存在这里。
    user_data: PathBuf,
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
            filter: None,
            glyphs: None,
            user_data: PathBuf::from(&options.user_data),
        })
    }

    pub(crate) fn is_composing(&self) -> bool {
        self.session.status().is_composing
    }

    /// 把 librime 的一条候选写成宿主的候选行；`index` 是它在当前片段里的绝对下标。
    fn row(
        &self,
        session: u64,
        index: usize,
        candidate: shurufa_rime_core::Candidate,
        highlighted: usize,
    ) -> Candidate {
        Candidate {
            id: CandidateId {
                session,
                generation: self.generation,
                index,
            },
            text: candidate.text,
            code: String::new(),
            annotation: candidate.comment,
            source: 0,
            corrected: false,
            highlighted: index == highlighted,
            fixed_position: None,
            translation_reserved: false,
            translation: None,
            translation_runs: Vec::new(),
        }
    }

    /// 从绝对下标 `start` 起至多 `limit` 条候选，带着各自的绝对下标。
    fn numbered(&self, start: usize, limit: usize) -> Vec<(usize, shurufa_rime_core::Candidate)> {
        (start..)
            .zip(self.session.candidates(start, limit))
            .collect()
    }

    /// 当前片段里首字合码的候选，按 librime 的顺序，至多 `limit` 条；只扫前 [`FILTER_SCAN_LIMIT`] 条。
    fn filtered(
        &self,
        matcher: &GlyphMatcher,
        limit: usize,
    ) -> Vec<(usize, shurufa_rime_core::Candidate)> {
        const CHUNK: usize = 64;
        let mut kept = Vec::new();
        let mut start = 0;
        while start < FILTER_SCAN_LIMIT && kept.len() < limit {
            let chunk = self.numbered(start, CHUNK);
            let exhausted = chunk.len() < CHUNK;
            kept.extend(chunk.into_iter().filter(|(_, candidate)| {
                candidate
                    .text
                    .chars()
                    .next()
                    .is_some_and(|first| matcher.matches(first))
            }));
            if exhausted {
                break;
            }
            start += CHUNK;
        }
        kept.truncate(limit);
        kept
    }

    /// 组字在进行且光标在末尾时的原始输入与已确认的字：能进入字形筛选、筛选仍然成立的前提。
    fn composing_at_end(&self) -> Option<(String, String)> {
        if !self.is_composing() {
            return None;
        }
        let input = self.session.input();
        if self.session.caret() != input.len() {
            return None;
        }
        let context = self.session.context();
        let confirmed = context.preedit.get(..context.selection.start)?.to_owned();
        Some((input, confirmed))
    }

    /// 仍属于眼下这段组字的筛选。
    fn active_filter(&self) -> Option<&GlyphFilter> {
        let filter = self.filter.as_ref()?;
        let (input, confirmed) = self.composing_at_end()?;
        (filter.input == input && filter.confirmed == confirmed).then_some(filter)
    }

    /// 当前片段尚未确认的原始输入：固定排位按它记。
    fn segment_input(&self) -> String {
        let context = self.session.context();
        let input = self.session.input();
        let rest = context.preedit.get(context.selection.start..).unwrap_or("");
        // 去掉自动分隔的空格，剩下的字节数就是尚未确认的原始输入长度。
        let pending = rest.bytes().filter(|byte| *byte != b' ').count();
        input
            .get(input.len().saturating_sub(pending)..)
            .unwrap_or(&input)
            .to_owned()
    }

    /// 当前片段的固定排位；字形筛选有码时不套用（筛出来的序列以筛选为准）。
    fn slots(&self) -> Option<Slots> {
        if self
            .active_filter()
            .is_some_and(|filter| filter.matcher.is_some())
        {
            return None;
        }
        let input = self.segment_input();
        rime_positions::store(&self.user_data)
            .slots(&input)
            .cloned()
    }

    /// 固定排位下显示序列的头部：固定的文本在候选里找得到的，放到各自的格子上，其余按 librime 的顺序补位。
    /// 只看前 [`ARRANGE_SCAN`] 条，头部之后显示位置与 librime 的下标相同。没有固定项找得到时为 `None`。
    fn arranged_head(&self) -> Option<Vec<(usize, shurufa_rime_core::Candidate)>> {
        let slots = self.slots()?;
        let mut fixed = BTreeMap::new();
        let mut rest = Vec::new();
        for row in self.numbered(0, ARRANGE_SCAN) {
            let slot = slots
                .iter()
                .find(|(_, text)| **text == row.1.text)
                .map(|(position, _)| usize::from(*position).saturating_sub(1));
            match slot {
                Some(slot) if !fixed.contains_key(&slot) => {
                    fixed.insert(slot, row);
                }
                _ => rest.push(row),
            }
        }
        if fixed.is_empty() {
            return None;
        }
        let mut head = Vec::with_capacity(rest.len() + fixed.len());
        let mut rest = rest.into_iter();
        loop {
            if let Some(row) = fixed.remove(&head.len()) {
                head.push(row);
            } else if let Some(row) = rest.next() {
                head.push(row);
            } else {
                break;
            }
        }
        // 候选不够排到某个固定的格子时，那些固定项接在最后。
        head.extend(fixed.into_values());
        Some(head)
    }

    /// 组字刚变过、或固定排位刚改过之后，把 librime 的高亮移到显示序列的第 0 格：
    /// 固定在第 1 位的候选要成为空格上屏的那一条。
    fn sync_first_slot(&self) {
        if let Some((index, _)) = self
            .arranged_head()
            .and_then(|head| head.into_iter().next())
        {
            self.session.highlight(index);
        }
    }

    /// 固定（`Some(位置)`）或取消固定（`None`）一条候选。
    fn reposition(
        &self,
        id: &CandidateId,
        session: u64,
        position: Option<u8>,
    ) -> Result<bool, String> {
        let candidate = (!self.stale(id, session))
            .then(|| self.session.candidates(id.index, 1).into_iter().next())
            .flatten()
            .ok_or_else(|| RuntimeError::StaleCandidate.to_string())?;
        let input = self.segment_input();
        {
            let mut positions = rime_positions::store(&self.user_data);
            match position {
                Some(position) => positions.fix(&input, &candidate.text, position)?,
                None => {
                    positions.clear(&input, &candidate.text)?;
                }
            }
        }
        self.session.highlight(0);
        self.sync_first_slot();
        Ok(true)
    }

    /// 当前要显示的候选序列：筛选码不为空时是合码的那些，否则是 librime 的全部。
    /// 返回高亮所在的页号、这一页的候选和后面是否还有。
    fn page(
        &self,
        highlighted: usize,
        page_size: usize,
    ) -> (usize, Vec<(usize, shurufa_rime_core::Candidate)>, bool) {
        let Some(matcher) = self
            .active_filter()
            .and_then(|filter| filter.matcher.as_ref())
        else {
            let head = self.arranged_head();
            let position = head
                .as_ref()
                .and_then(|head| head.iter().position(|(index, _)| *index == highlighted))
                .unwrap_or(highlighted);
            let page = position / page_size;
            let start = page * page_size;
            // 多读一条，用来判断后面还有没有下一页。
            let mut rows: Vec<_> = match head {
                Some(head) if start < head.len() => {
                    let mut rows: Vec<_> =
                        head.into_iter().skip(start).take(page_size + 1).collect();
                    // 头部到头了：后面的显示位置与 librime 的下标相同。
                    if rows.len() <= page_size {
                        let next = start + rows.len();
                        rows.extend(self.numbered(next, page_size + 1 - rows.len()));
                    }
                    rows
                }
                _ => self.numbered(start, page_size + 1),
            };
            let more = rows.len() > page_size;
            rows.truncate(page_size);
            return (page, rows, more);
        };
        let kept = self.filtered(matcher, usize::MAX);
        let position = kept
            .iter()
            .position(|(index, _)| *index == highlighted)
            .unwrap_or(0);
        let page = position / page_size;
        let more = kept.len() > (page + 1) * page_size;
        let rows = kept
            .into_iter()
            .skip(page * page_size)
            .take(page_size)
            .collect();
        (page, rows, more)
    }

    /// 以 `base`（原会话的空闲视图，带着标点、全半角、焦点、页大小等宿主状态）为底，填入 librime 的组字
    /// 与高亮所在的那一页。librime 没有组字时原样返回 `base`。
    ///
    /// `tab_filter` 是 Tab 字形筛选的开关：开着且组字在末尾时 `spelling_symbols` 带 Tab，宿主据此把 Tab
    /// 当字符送来而不是翻页。
    pub(crate) fn view(&self, mut base: View, tab_filter: bool) -> View {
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
        let (page, rows, more) = self.page(context.highlighted, page_size);
        let mut candidates: Vec<Candidate> = rows
            .into_iter()
            .map(|(index, candidate)| self.row(base.session, index, candidate, context.highlighted))
            .collect();
        let filter = self.active_filter();
        // 固定排位的候选带上它的位置，宿主据此画标记。
        if let Some(slots) = self.slots() {
            for row in &mut candidates {
                row.fixed_position = slots
                    .iter()
                    .find(|(_, text)| **text == row.text)
                    .map(|(position, _)| *position);
            }
        }

        base.prediction = false;
        base.local_mode = "none".to_owned();
        // 与原会话一致：能进入字形筛选或已在筛选里时列出 Tab（已在筛选里的 Tab 被吞掉，不交给宿主翻页）。
        base.spelling_symbols =
            if tab_filter && (filter.is_some() || self.composing_at_end().is_some()) {
                "\t".to_owned()
            } else {
                String::new()
            };
        base.dedicated_english = false;
        base.generation = self.generation;
        base.phrase_prefix = prefix.to_owned();
        // librime 用空格显示自动切分的音节边界；宿主一直显示的是 `'`，照旧。
        base.preedit = rest.replace(' ', "'");
        // 筛选码不进组字原文，只在预编辑的拼音后面接上分隔和码。
        if let Some(filter) = filter {
            base.preedit.push(FILTER_MARK);
            base.preedit.push_str(&filter.code);
        }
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
        let rows = match self
            .active_filter()
            .and_then(|filter| filter.matcher.as_ref())
        {
            Some(matcher) => self.filtered(matcher, ALL_CANDIDATES_LIMIT),
            None => self.numbered(0, ALL_CANDIDATES_LIMIT),
        };
        CandidateSnapshot {
            session,
            generation: self.generation,
            preedit: context.preedit,
            reading: String::new(),
            candidates: rows
                .into_iter()
                .map(|(index, candidate)| self.row(session, index, candidate, context.highlighted))
                .collect(),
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
        self.filter = None;
        self.generation += 1;
        commit
    }

    /// 丢弃组字，不上屏。
    pub(crate) fn discard(&mut self) {
        self.session.clear();
        self.filter = None;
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

    /// 给筛选码添一个字母。筛完一条不剩的字母不收：多半是笔顺或部件记错了，留着原来的候选让人改。
    fn push_filter_key(&mut self, key: u8) {
        let Some(mut code) = self.filter.as_ref().map(|filter| filter.code.clone()) else {
            return;
        };
        if code.len() >= FILTER_CODE_LIMIT {
            return;
        }
        code.push(char::from(key));
        self.set_filter_code(code, false);
    }

    /// Backspace：删一个字母，没有码时退出筛选。
    fn pop_filter_key(&mut self) {
        let Some(mut code) = self.filter.as_ref().map(|filter| filter.code.clone()) else {
            return;
        };
        if code.pop().is_none() {
            self.filter = None;
        } else if code.is_empty() {
            if let Some(filter) = self.filter.as_mut() {
                filter.code.clear();
                filter.matcher = None;
            }
            self.session.highlight(0);
        } else {
            self.set_filter_code(code, true);
        }
    }

    /// 换成筛选码 `code` 并把高亮移到第一条合码的候选上。没有合码的候选或查不了词库时：
    /// `or_exit` 为假就保持原状，为真就退出筛选。
    fn set_filter_code(&mut self, code: String, or_exit: bool) {
        let matcher = self
            .glyphs
            .as_ref()
            .and_then(|glyphs| glyphs.matcher(&code).ok());
        let first = matcher
            .as_ref()
            .and_then(|matcher| self.filtered(matcher, 1).first().map(|(index, _)| *index));
        match (self.filter.as_mut(), matcher, first) {
            (Some(filter), Some(matcher), Some(first)) => {
                filter.code = code;
                filter.matcher = Some(matcher);
                self.session.highlight(first);
            }
            _ if or_exit => self.filter = None,
            _ => {}
        }
    }

    /// 字形筛选对一个动作的处理：`Some(handled)` 表示动作到此为止，`None` 表示照常处理。
    /// `dictionary` 是笔画词库的路径，开关关着时为 `None`。
    fn filter_action(
        &mut self,
        action: &Action,
        page_size: usize,
        dictionary: Option<&Path>,
    ) -> Option<bool> {
        if self.filter.is_some() && self.active_filter().is_none() {
            self.filter = None;
        }
        let filtering = self.filter.is_some();
        match action {
            // Tab 进入筛选；已在筛选里、或进不了的 Tab 吞掉，不进组字。
            Action::Character { value: b'\t', .. } => {
                if let (false, Some(path), Some((input, confirmed))) =
                    (filtering, dictionary, self.composing_at_end())
                {
                    if self.glyphs.is_none() {
                        self.glyphs = GlyphDictionary::open(path).ok();
                    }
                    if self.glyphs.is_some() {
                        self.filter = Some(GlyphFilter {
                            input,
                            confirmed,
                            code: String::new(),
                            matcher: None,
                        });
                    }
                }
                return Some(true);
            }
            Action::Character { value, .. } if filtering && value.is_ascii_lowercase() => {
                self.push_filter_key(*value);
                return Some(true);
            }
            Action::Character { value, .. } if filtering && value.is_ascii_uppercase() => {
                return Some(true);
            }
            Action::Command(Command::Backspace) if filtering => {
                self.pop_filter_key();
                return Some(true);
            }
            // 移动光标和向后删先退出筛选，再照常处理。
            Action::Command(
                Command::MoveLeft
                | Command::MoveRight
                | Command::MoveHome
                | Command::MoveEnd
                | Command::DeleteForward
                | Command::ConversionLeft
                | Command::ConversionRight,
            )
            | Action::SegmentBackspace
            | Action::SegmentMoveLeft
            | Action::SegmentMoveRight => {
                self.filter = None;
                return None;
            }
            _ => {}
        }
        // 以下只在有筛选码时接管：数字选词、翻页和移动高亮都在筛过的序列上进行。
        // 当前片段有固定排位时同样接管：显示序列的头部与 librime 的顺序不同。
        let highlighted = self.session.context().highlighted;
        let matcher = self
            .filter
            .as_ref()
            .and_then(|filter| filter.matcher.as_ref());
        let filtering = matcher.is_some();
        let kept: Vec<usize> = match matcher {
            Some(matcher) => self.filtered(matcher, usize::MAX),
            None => self.arranged_head()?,
        }
        .into_iter()
        .map(|(index, _)| index)
        .collect();
        let position = match kept.iter().position(|index| *index == highlighted) {
            Some(position) => position,
            None if filtering => 0,
            // 固定排位的头部之后，显示位置与 librime 的下标相同，照常处理。
            None => return None,
        };
        let page_start = position / page_size * page_size;
        let last = kept.len().checked_sub(1)?;
        if !filtering {
            // 走出头部的那一步：目标的显示位置就是它在 librime 里的下标。
            match action {
                Action::NextPage if page_start + page_size > last => {
                    return Some(self.highlight_existing(page_start + page_size));
                }
                Action::NextCandidate if position == last => {
                    return Some(self.highlight_existing(position + 1));
                }
                Action::LastCandidate => return None,
                _ => {}
            }
        }
        let target = match action {
            Action::Character { value, .. } if value.is_ascii_digit() => {
                let slot = match value {
                    b'1'..=b'9' => Some(usize::from(value - b'1')),
                    _ if page_size >= usize::from(MAX_CANDIDATE_PAGE_SIZE) => Some(9),
                    _ => None,
                };
                if let Some(index) = slot.filter(|slot| *slot < page_size).and_then(|slot| {
                    kept.get(page_start + slot)
                        .copied()
                        .or((!filtering).then_some(page_start + slot))
                }) {
                    self.session.select(index);
                }
                return Some(true);
            }
            Action::NextPage if page_start + page_size <= last => page_start + page_size,
            Action::NextPage => position,
            Action::PreviousPage => page_start.saturating_sub(page_size),
            Action::NextCandidate => (position + 1).min(last),
            Action::PreviousCandidate => position.saturating_sub(1),
            Action::FirstCandidate | Action::FirstCandidateOrHome => 0,
            Action::LastCandidate => last,
            _ => return None,
        };
        self.session.highlight(kept[target]);
        Some(true)
    }

    /// 执行一个归 librime 的动作。`base` 的用途同 [`RimeTyping::view`]。针对旧候选的选择按原会话的
    /// 约定报 [`RuntimeError::StaleCandidate`]，不作用在新的候选上。
    /// `dictionary` 是 Tab 字形筛选用的笔画词库路径，开关关着时为 `None`。
    pub(crate) fn dispatch(
        &mut self,
        action: Action,
        base: View,
        dictionary: Option<&Path>,
    ) -> Result<Transition, String> {
        let stale = || Err(RuntimeError::StaleCandidate.to_string());
        let composition = (self.session.input(), self.session.context().selection.start);
        let page_size = base.page_size.max(1);
        if let Some(handled) = self.filter_action(&action, page_size, dictionary) {
            let commit = self.session.take_commit();
            self.generation += 1;
            let commit_context = commit.as_ref().map(|_| OutputContext {
                scheme: base.scheme,
                local_mode: "none".to_owned(),
                script_conversion: base.script_conversion,
                typing_statistics: true,
            });
            return Ok(Transition {
                handled,
                commit,
                commit_context,
                diagnostic: None,
                view: self.view(base, dictionary.is_some()),
            });
        }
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
            // 以词定字：上屏这条候选的首个或末个汉字（连同已确认的字）并结束组字；候选里没有汉字时不处理，
            // 组字原样留着。字是用户直接指定的，不经 librime 的选择与学习，与原会话一致。
            Action::SelectEdge(id, edge) => {
                let candidate = (!self.stale(&id, base.session))
                    .then(|| self.session.candidates(id.index, 1).into_iter().next())
                    .flatten();
                let Some(candidate) = candidate else {
                    return stale();
                };
                let character = edge.character(&candidate.text);
                if !character.is_empty() {
                    let context = self.session.context();
                    let confirmed = context
                        .preedit
                        .get(..context.selection.start)
                        .unwrap_or_default();
                    finished = Some(format!("{confirmed}{character}"));
                    self.session.clear();
                    self.filter = None;
                }
                finished.is_some()
            }
            // 置顶就是固定到第 1 位。
            Action::PinCandidate(id) => self.reposition(&id, base.session, Some(1))?,
            Action::FixCandidatePosition(id, position) => {
                self.reposition(&id, base.session, Some(position))?
            }
            Action::ClearCandidatePosition(id) => self.reposition(&id, base.session, None)?,
            Action::ResetCache => true,
        };
        // 组字变了（多打了一个字母、确认了一段）：固定在第 1 位的候选要成为高亮，空格上屏的才是它。
        if (self.session.input(), self.session.context().selection.start) != composition {
            self.sync_first_slot();
        }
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
            view: self.view(base, dictionary.is_some()),
        })
    }
}
