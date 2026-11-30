//! librime 官方 C API 的最小安全封装。
//!
//! 组字、候选、高亮、选择、提交和学习全部由 librime 一处负责，这里不保存任何候选状态：
//! [`Session`] 的每个方法都是一次同步调用，返回时结果已经确定，没有后台结果会在之后改变它。
//! 候选一律用当前片段里的绝对下标指代，分页由调用方按自己的页大小从高亮下标推导。
//! 决策依据见 `.agents/notes/proposed/architecture/2026-11-29-librime-input-core.md`。
//!
//! librime 在进程里只有一份全局状态，所以 [`Rime::start`] 每个进程只能成功一次。

mod ffi;
pub mod keys;
#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::ffi::{c_char, c_int, CStr, CString};
use std::fmt;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// librime 运行需要的路径。
#[derive(Debug, Clone)]
pub struct Directories {
    /// `librime.1.dylib` 的完整路径；插件目录 `rime-plugins` 在它旁边。
    pub library: PathBuf,
    /// 只读的共享数据目录（OpenCC 数据等）。
    pub shared_data: PathBuf,
    /// 方案、预编译结果与用户词典所在的目录，librime 会写它。
    pub user_data: PathBuf,
    /// 日志目录。
    pub log: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// 本进程已经启动过 librime。
    AlreadyStarted,
    /// 路径不是有效的 C 字符串。
    InvalidPath(PathBuf),
    /// 装载动态库或取函数表失败。
    Library(String),
    /// librime 没有给出会话。
    Session,
    /// 方案不存在或无法选用。
    Schema(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyStarted => {
                formatter.write_str("librime is already started in this process")
            }
            Self::InvalidPath(path) => write!(formatter, "invalid path: {}", path.display()),
            Self::Library(reason) => formatter.write_str(reason),
            Self::Session => formatter.write_str("librime did not create a session"),
            Self::Schema(schema) => write!(formatter, "cannot select schema {schema}"),
        }
    }
}

impl std::error::Error for Error {}

static STARTED: AtomicBool = AtomicBool::new(false);

/// 已启动的 librime。丢弃时结束 librime 并落盘用户词典；同一进程不能再次启动。
pub struct Rime {
    functions: ffi::Functions,
}

// SAFETY: `Functions` 只含指向库内静态代码的函数指针；librime 的服务层对会话表加锁，
// 不同会话可以在不同线程上使用。单个会话的串行使用由 `Session` 不实现 `Sync` 保证。
#[allow(unsafe_code)]
unsafe impl Send for Rime {}
#[allow(unsafe_code)]
unsafe impl Sync for Rime {}

fn c_path(path: &Path) -> Result<CString, Error> {
    CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| Error::InvalidPath(path.to_owned()))
}

/// 复制一段 librime 给出的 C 字符串；空指针读作空串。
#[allow(unsafe_code)]
fn owned(pointer: *const c_char) -> String {
    if pointer.is_null() {
        return String::new();
    }
    // SAFETY: 非空指针来自 librime，指向以 NUL 结尾、在对应的 free 调用之前有效的字符串。
    unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned()
}

impl Rime {
    /// 装载并启动 librime，必要时重新编译方案（`build/` 已是最新时很快返回）。
    #[allow(unsafe_code)]
    pub fn start(directories: &Directories) -> Result<Arc<Self>, Error> {
        if STARTED.swap(true, Ordering::SeqCst) {
            return Err(Error::AlreadyStarted);
        }
        let prepared = (|| {
            let functions = ffi::Functions::load(&directories.library).map_err(Error::Library)?;
            Ok((
                functions,
                c_path(&directories.shared_data)?,
                c_path(&directories.user_data)?,
                c_path(&directories.log)?,
            ))
        })();
        let (functions, shared, user, log) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                // 还没有碰过 librime 的全局状态，允许调用方改正路径后重试。
                STARTED.store(false, Ordering::SeqCst);
                return Err(error);
            }
        };
        let mut traits = ffi::RimeTraits {
            data_size: ffi::data_size::<ffi::RimeTraits>(),
            shared_data_dir: shared.as_ptr(),
            user_data_dir: user.as_ptr(),
            distribution_name: c"Shurufa".as_ptr(),
            distribution_code_name: c"shurufa".as_ptr(),
            distribution_version: c"0".as_ptr(),
            app_name: c"rime.shurufa".as_ptr(),
            modules: std::ptr::null(),
            // 只记警告及以上。
            min_log_level: 1,
            log_dir: log.as_ptr(),
            prebuilt_data_dir: std::ptr::null(),
            staging_dir: std::ptr::null(),
        };
        // SAFETY: `traits` 按 librime 的约定初始化，字符串指针在这几次调用期间有效，librime 会复制它们。
        unsafe {
            (functions.setup)(&mut traits);
            (functions.initialize)(&mut traits);
            if (functions.start_maintenance)(0) != 0 {
                (functions.join_maintenance_thread)();
            }
        }
        Ok(Arc::new(Self { functions }))
    }

    /// librime 的版本号。
    #[allow(unsafe_code)]
    pub fn version(&self) -> String {
        // SAFETY: 返回库内静态字符串。
        owned(unsafe { (self.functions.get_version)() })
    }

    /// 已部署的方案里有没有 `schema`：打开它编译后的配置，核对里面记的方案名。
    ///
    /// librime 选用一个不存在的方案也报成功，得到的是一个什么键都不处理的会话，所以建会话前先查。
    #[allow(unsafe_code)]
    fn has_schema(&self, schema: &CStr) -> bool {
        let mut config = ffi::RimeConfig {
            ptr: std::ptr::null_mut(),
        };
        // SAFETY: 两个字符串都以 NUL 结尾；`config` 只在打开成功后使用并且只关闭一次；
        // 取回的字符串归配置所有，在关闭之前比较完。
        unsafe {
            if (self.functions.schema_open)(schema.as_ptr(), &mut config) == 0 {
                return false;
            }
            let recorded =
                (self.functions.config_get_cstring)(&mut config, c"schema/schema_id".as_ptr());
            let found = !recorded.is_null() && CStr::from_ptr(recorded) == schema;
            (self.functions.config_close)(&mut config);
            found
        }
    }

    /// 新建一个使用 `schema` 方案的会话；方案没有部署时报 [`Error::Schema`]。
    #[allow(unsafe_code)]
    pub fn create_session(self: &Arc<Self>, schema: &str) -> Result<Session, Error> {
        let name = CString::new(schema).map_err(|_| Error::Schema(schema.to_owned()))?;
        if !self.has_schema(&name) {
            return Err(Error::Schema(schema.to_owned()));
        }
        // SAFETY: librime 已启动。
        let id = unsafe { (self.functions.create_session)() };
        if id == 0 {
            return Err(Error::Session);
        }
        let session = Session {
            rime: Arc::clone(self),
            id,
            single_thread: PhantomData,
        };
        // SAFETY: `id` 是刚创建的会话，`name` 是有效的 C 字符串。
        if unsafe { (self.functions.select_schema)(id, name.as_ptr()) } == 0 {
            return Err(Error::Schema(schema.to_owned()));
        }
        Ok(session)
    }
}

impl Drop for Rime {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: 所有 `Session` 都持有 `Arc<Rime>`，到这里已全部销毁。
        unsafe { (self.functions.finalize)() };
    }
}

/// 一条候选。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub text: String,
    pub comment: String,
}

/// 某一时刻的组字状态，是 librime 状态的拷贝。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Context {
    /// 组字区文本：已确认的字加上未转换的拼写。
    pub preedit: String,
    /// 光标在 `preedit` 里的字节位置。
    pub cursor: usize,
    /// 当前待选片段在 `preedit` 里的字节范围；它之前是已确认的字。
    pub selection: std::ops::Range<usize>,
    /// 当前片段有候选。
    pub has_candidates: bool,
    /// 高亮候选在当前片段里的绝对下标。
    pub highlighted: usize,
    /// 此刻按确认键会上屏的文本。
    pub commit_preview: String,
}

/// 会话状态。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    pub schema_id: String,
    pub is_composing: bool,
    pub is_ascii_mode: bool,
}

/// 一个输入会话。可以移到别的线程，但同一时刻只能在一个线程上使用。
pub struct Session {
    rime: Arc<Rime>,
    id: ffi::SessionId,
    single_thread: PhantomData<Cell<()>>,
}

impl Session {
    fn functions(&self) -> &ffi::Functions {
        &self.rime.functions
    }

    /// 送入一个按键（键码见 [`keys`]）。返回 librime 是否处理了它；没处理的键应交还应用。
    #[allow(unsafe_code)]
    pub fn process_key(&self, keycode: u32, modifiers: u32) -> bool {
        // SAFETY: `self.id` 在 `Session` 存活期间有效。
        unsafe {
            (self.functions().process_key)(self.id, keycode as c_int, modifiers as c_int) != 0
        }
    }

    /// 取走上一次调用产生的上屏文本；没有则为 `None`。
    #[allow(unsafe_code)]
    pub fn take_commit(&self) -> Option<String> {
        let mut commit = ffi::RimeCommit {
            data_size: ffi::data_size::<ffi::RimeCommit>(),
            text: std::ptr::null_mut(),
        };
        // SAFETY: `commit` 已按约定初始化；取到后复制文本再交还 librime 释放。
        unsafe {
            if (self.functions().get_commit)(self.id, &mut commit) == 0 {
                return None;
            }
            let text = owned(commit.text);
            (self.functions().free_commit)(&mut commit);
            Some(text)
        }
    }

    /// 当前的组字状态。
    #[allow(unsafe_code)]
    pub fn context(&self) -> Context {
        // SAFETY: 全零对这个只含整数与指针的 C 结构体是有效值。
        let mut raw: ffi::RimeContext = unsafe { std::mem::zeroed() };
        raw.data_size = ffi::data_size::<ffi::RimeContext>();
        // SAFETY: `raw` 已按约定初始化。
        if unsafe { (self.functions().get_context)(self.id, &mut raw) } == 0 {
            return Context::default();
        }
        let index = |value: c_int| usize::try_from(value).unwrap_or(0);
        let context = Context {
            preedit: owned(raw.composition.preedit),
            cursor: index(raw.composition.cursor_pos),
            selection: index(raw.composition.sel_start)..index(raw.composition.sel_end),
            has_candidates: raw.menu.num_candidates > 0,
            // librime 只给页号与页内下标，两者合起来就是片段里的绝对下标。
            highlighted: index(raw.menu.page_no) * index(raw.menu.page_size)
                + index(raw.menu.highlighted_candidate_index),
            commit_preview: owned(raw.commit_text_preview),
        };
        // SAFETY: `raw` 由上面的 get_context 填充，只释放一次。
        unsafe { (self.functions().free_context)(&mut raw) };
        context
    }

    /// 当前片段里从绝对下标 `start` 起至多 `limit` 条候选；不足时返回实际有的。
    #[allow(unsafe_code)]
    pub fn candidates(&self, start: usize, limit: usize) -> Vec<Candidate> {
        let Ok(first) = c_int::try_from(start) else {
            return Vec::new();
        };
        // SAFETY: 全零是这个游标的初始状态。
        let mut iterator: ffi::RimeCandidateListIterator = unsafe { std::mem::zeroed() };
        // SAFETY: `iterator` 可写；没有候选菜单时返回假且不留下需要释放的东西。
        if unsafe { (self.functions().candidate_list_from_index)(self.id, &mut iterator, first) }
            == 0
        {
            return Vec::new();
        }
        let mut candidates = Vec::with_capacity(limit.min(64));
        // SAFETY: 游标由上面的调用初始化；每次 next 成功后 `candidate` 指向 librime 持有的字符串，
        // 这里立即复制；最后用 end 释放。期间没有对本会话的其他调用。
        unsafe {
            while candidates.len() < limit
                && (self.functions().candidate_list_next)(&mut iterator) != 0
            {
                candidates.push(Candidate {
                    text: owned(iterator.candidate.text),
                    comment: owned(iterator.candidate.comment),
                });
            }
            (self.functions().candidate_list_end)(&mut iterator);
        }
        candidates
    }

    /// 会话状态。
    #[allow(unsafe_code)]
    pub fn status(&self) -> Status {
        // SAFETY: 全零对这个只含整数与指针的 C 结构体是有效值。
        let mut raw: ffi::RimeStatus = unsafe { std::mem::zeroed() };
        raw.data_size = ffi::data_size::<ffi::RimeStatus>();
        // SAFETY: `raw` 已按约定初始化。
        if unsafe { (self.functions().get_status)(self.id, &mut raw) } == 0 {
            return Status::default();
        }
        let status = Status {
            schema_id: owned(raw.schema_id),
            is_composing: raw.is_composing != 0,
            is_ascii_mode: raw.is_ascii_mode != 0,
        };
        // SAFETY: `raw` 由上面的 get_status 填充，只释放一次。
        unsafe { (self.functions().free_status)(&mut raw) };
        status
    }

    /// 尚未上屏的原始输入。
    #[allow(unsafe_code)]
    pub fn input(&self) -> String {
        // SAFETY: 返回的指针在下一次会话调用之前有效，这里立即复制。
        owned(unsafe { (self.functions().get_input)(self.id) })
    }

    /// 光标在原始输入里的字节位置。
    #[allow(unsafe_code)]
    pub fn caret(&self) -> usize {
        // SAFETY: `self.id` 有效。
        unsafe { (self.functions().get_caret_pos)(self.id) }
    }

    /// 选用当前片段里绝对下标为 `index` 的候选；没有这条候选时返回假，状态不变。
    #[allow(unsafe_code)]
    pub fn select(&self, index: usize) -> bool {
        // SAFETY: 越界下标由 librime 拒绝并返回假。
        unsafe { (self.functions().select_candidate)(self.id, index) != 0 }
    }

    /// 把高亮移到绝对下标 `index`（越界时落在最后一条）；高亮没有变化时返回假。
    #[allow(unsafe_code)]
    pub fn highlight(&self, index: usize) -> bool {
        // SAFETY: 同上。
        unsafe { (self.functions().highlight_candidate)(self.id, index) != 0 }
    }

    /// 请求从用户词典里删除绝对下标为 `index` 的候选。返回该位置是否有候选；
    /// 只有用户词典里的词条会真正被删掉，词库自带的词条不受影响。
    #[allow(unsafe_code)]
    pub fn delete(&self, index: usize) -> bool {
        // SAFETY: 同上。
        unsafe { (self.functions().delete_candidate)(self.id, index) != 0 }
    }

    /// 丢弃当前组字。
    #[allow(unsafe_code)]
    pub fn clear(&self) {
        // SAFETY: `self.id` 有效。
        unsafe { (self.functions().clear_composition)(self.id) }
    }

    /// 把当前组字按现状上屏（焦点离开时用）；文本用 [`Session::take_commit`] 取。
    #[allow(unsafe_code)]
    pub fn commit_composition(&self) -> bool {
        // SAFETY: `self.id` 有效。
        unsafe { (self.functions().commit_composition)(self.id) != 0 }
    }

    /// 设置方案开关（如 `ascii_mode`、`full_shape`）。名字含 NUL 时不做任何事。
    #[allow(unsafe_code)]
    pub fn set_option(&self, name: &str, value: bool) {
        if let Ok(name) = CString::new(name) {
            // SAFETY: `name` 是有效的 C 字符串。
            unsafe { (self.functions().set_option)(self.id, name.as_ptr(), c_int::from(value)) }
        }
    }

    /// 读取方案开关。
    #[allow(unsafe_code)]
    pub fn option(&self, name: &str) -> bool {
        let Ok(name) = CString::new(name) else {
            return false;
        };
        // SAFETY: `name` 是有效的 C 字符串。
        unsafe { (self.functions().get_option)(self.id, name.as_ptr()) != 0 }
    }
}

impl Drop for Session {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.id` 只销毁这一次；`self.rime` 保证 librime 仍在运行。
        unsafe { (self.functions().destroy_session)(self.id) };
    }
}
