//! `rime_api.h`（librime 1.17）里用到的结构体镜像与函数表装载。
//!
//! 函数表 `RimeApi` 以 `data_size` 开头，之后按固定顺序排列函数指针；这里只按下标取用到的入口，
//! 取之前用 `data_size` 核对该入口确实存在，装载到更旧的库时报错而不是越界。

use std::ffi::{c_char, c_int, c_void, CString};
use std::path::Path;

pub(crate) type SessionId = usize;
pub(crate) type Bool = c_int;

#[repr(C)]
pub(crate) struct RimeTraits {
    pub data_size: c_int,
    pub shared_data_dir: *const c_char,
    pub user_data_dir: *const c_char,
    pub distribution_name: *const c_char,
    pub distribution_code_name: *const c_char,
    pub distribution_version: *const c_char,
    pub app_name: *const c_char,
    pub modules: *const *const c_char,
    pub min_log_level: c_int,
    pub log_dir: *const c_char,
    pub prebuilt_data_dir: *const c_char,
    pub staging_dir: *const c_char,
}

#[repr(C)]
pub(crate) struct RimeComposition {
    pub length: c_int,
    pub cursor_pos: c_int,
    pub sel_start: c_int,
    pub sel_end: c_int,
    pub preedit: *mut c_char,
}

#[repr(C)]
pub(crate) struct RimeCandidate {
    pub text: *mut c_char,
    pub comment: *mut c_char,
    pub reserved: *mut c_void,
}

/// 按绝对下标遍历当前片段候选的游标；`candidate` 里的字符串归 librime 所有，由 next/end 释放。
#[repr(C)]
pub(crate) struct RimeCandidateListIterator {
    pub ptr: *mut c_void,
    pub index: c_int,
    pub candidate: RimeCandidate,
}

#[repr(C)]
pub(crate) struct RimeMenu {
    pub page_size: c_int,
    pub page_no: c_int,
    pub is_last_page: Bool,
    pub highlighted_candidate_index: c_int,
    pub num_candidates: c_int,
    pub candidates: *mut RimeCandidate,
    pub select_keys: *mut c_char,
}

#[repr(C)]
pub(crate) struct RimeContext {
    pub data_size: c_int,
    pub composition: RimeComposition,
    pub menu: RimeMenu,
    pub commit_text_preview: *mut c_char,
    pub select_labels: *mut *mut c_char,
}

#[repr(C)]
pub(crate) struct RimeCommit {
    pub data_size: c_int,
    pub text: *mut c_char,
}

#[repr(C)]
pub(crate) struct RimeStatus {
    pub data_size: c_int,
    pub schema_id: *mut c_char,
    pub schema_name: *mut c_char,
    pub is_disabled: Bool,
    pub is_composing: Bool,
    pub is_ascii_mode: Bool,
    pub is_full_shape: Bool,
    pub is_simplified: Bool,
    pub is_traditional: Bool,
    pub is_ascii_punct: Bool,
}

/// 一份打开的配置；用完交还 `config_close`。
#[repr(C)]
pub(crate) struct RimeConfig {
    pub ptr: *mut c_void,
}

/// 带 `data_size` 的结构体按 librime 的约定初始化：`data_size` 是其后内容的字节数。
pub(crate) fn data_size<T>() -> c_int {
    (std::mem::size_of::<T>() - std::mem::size_of::<c_int>()) as c_int
}

/// 函数表里各入口的下标（从 0 起），顺序取自 `rime_api.h` 的 `RimeApi` 定义。
pub(crate) mod slot {
    pub const SETUP: usize = 0;
    pub const INITIALIZE: usize = 2;
    pub const FINALIZE: usize = 3;
    pub const START_MAINTENANCE: usize = 4;
    pub const JOIN_MAINTENANCE_THREAD: usize = 6;
    pub const CREATE_SESSION: usize = 13;
    pub const DESTROY_SESSION: usize = 15;
    pub const PROCESS_KEY: usize = 18;
    pub const COMMIT_COMPOSITION: usize = 19;
    pub const CLEAR_COMPOSITION: usize = 20;
    pub const GET_COMMIT: usize = 21;
    pub const FREE_COMMIT: usize = 22;
    pub const GET_CONTEXT: usize = 23;
    pub const FREE_CONTEXT: usize = 24;
    pub const GET_STATUS: usize = 25;
    pub const FREE_STATUS: usize = 26;
    pub const SET_OPTION: usize = 27;
    pub const GET_OPTION: usize = 28;
    pub const SELECT_SCHEMA: usize = 34;
    pub const SCHEMA_OPEN: usize = 35;
    pub const CONFIG_CLOSE: usize = 37;
    pub const CONFIG_GET_CSTRING: usize = 42;
    pub const GET_INPUT: usize = 69;
    pub const GET_CARET_POS: usize = 70;
    pub const SELECT_CANDIDATE: usize = 71;
    pub const GET_VERSION: usize = 72;
    pub const CANDIDATE_LIST_NEXT: usize = 76;
    pub const CANDIDATE_LIST_END: usize = 77;
    pub const CANDIDATE_LIST_FROM_INDEX: usize = 79;
    pub const DELETE_CANDIDATE: usize = 86;
    pub const HIGHLIGHT_CANDIDATE: usize = 95;
    /// 本封装要求函数表至少包含到这个入口（librime 1.17 起提供）。
    pub const LAST_REQUIRED: usize = HIGHLIGHT_CANDIDATE;
}

const SLOT_COUNT: usize = slot::LAST_REQUIRED + 1;

#[repr(C)]
struct RimeApiTable {
    data_size: c_int,
    slots: [*const c_void; SLOT_COUNT],
}

/// 从函数表里取出的、本封装用到的全部入口。装载时一次取齐，任何一项缺失都在装载时报错。
pub(crate) struct Functions {
    pub setup: unsafe extern "C" fn(*mut RimeTraits),
    pub initialize: unsafe extern "C" fn(*mut RimeTraits),
    pub finalize: unsafe extern "C" fn(),
    pub start_maintenance: unsafe extern "C" fn(Bool) -> Bool,
    pub join_maintenance_thread: unsafe extern "C" fn(),
    pub create_session: unsafe extern "C" fn() -> SessionId,
    pub destroy_session: unsafe extern "C" fn(SessionId) -> Bool,
    pub process_key: unsafe extern "C" fn(SessionId, c_int, c_int) -> Bool,
    pub commit_composition: unsafe extern "C" fn(SessionId) -> Bool,
    pub clear_composition: unsafe extern "C" fn(SessionId),
    pub get_commit: unsafe extern "C" fn(SessionId, *mut RimeCommit) -> Bool,
    pub free_commit: unsafe extern "C" fn(*mut RimeCommit) -> Bool,
    pub get_context: unsafe extern "C" fn(SessionId, *mut RimeContext) -> Bool,
    pub free_context: unsafe extern "C" fn(*mut RimeContext) -> Bool,
    pub get_status: unsafe extern "C" fn(SessionId, *mut RimeStatus) -> Bool,
    pub free_status: unsafe extern "C" fn(*mut RimeStatus) -> Bool,
    pub set_option: unsafe extern "C" fn(SessionId, *const c_char, Bool),
    pub get_option: unsafe extern "C" fn(SessionId, *const c_char) -> Bool,
    pub select_schema: unsafe extern "C" fn(SessionId, *const c_char) -> Bool,
    pub schema_open: unsafe extern "C" fn(*const c_char, *mut RimeConfig) -> Bool,
    pub config_close: unsafe extern "C" fn(*mut RimeConfig) -> Bool,
    pub config_get_cstring: unsafe extern "C" fn(*mut RimeConfig, *const c_char) -> *const c_char,
    pub get_input: unsafe extern "C" fn(SessionId) -> *const c_char,
    pub get_caret_pos: unsafe extern "C" fn(SessionId) -> usize,
    pub get_version: unsafe extern "C" fn() -> *const c_char,
    pub select_candidate: unsafe extern "C" fn(SessionId, usize) -> Bool,
    pub delete_candidate: unsafe extern "C" fn(SessionId, usize) -> Bool,
    pub highlight_candidate: unsafe extern "C" fn(SessionId, usize) -> Bool,
    pub candidate_list_from_index:
        unsafe extern "C" fn(SessionId, *mut RimeCandidateListIterator, c_int) -> Bool,
    pub candidate_list_next: unsafe extern "C" fn(*mut RimeCandidateListIterator) -> Bool,
    pub candidate_list_end: unsafe extern "C" fn(*mut RimeCandidateListIterator),
}

impl Functions {
    /// 装载 `library` 指向的 librime 并取出函数表。库句柄不卸载：librime 持有进程级状态。
    #[allow(unsafe_code)]
    pub(crate) fn load(library: &Path) -> Result<Self, String> {
        let path = CString::new(library.as_os_str().as_encoded_bytes())
            .map_err(|_| "librime path contains a NUL byte".to_owned())?;
        // SAFETY: `path` 是以 NUL 结尾的有效 C 字符串；失败时返回空指针，下面已检查。
        let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return Err(format!("cannot load librime at {}", library.display()));
        }
        // SAFETY: `handle` 非空；符号名是静态的 NUL 结尾字符串。
        let entry = unsafe { libc::dlsym(handle, c"rime_get_api".as_ptr()) };
        if entry.is_null() {
            return Err("librime does not export rime_get_api".to_owned());
        }
        // SAFETY: `rime_get_api` 的签名是 `RimeApi* (*)(void)`，由 librime 的公开头文件保证。
        let get_api: unsafe extern "C" fn() -> *const RimeApiTable =
            unsafe { std::mem::transmute(entry) };
        // SAFETY: 该函数无参数，返回库内静态函数表的指针。
        let table = unsafe { get_api() };
        if table.is_null() {
            return Err("rime_get_api returned a null table".to_owned());
        }
        // SAFETY: `table` 非空，`data_size` 是结构体的第一个字段。
        let available = unsafe { (*table).data_size } as usize + std::mem::size_of::<c_int>();
        let required = std::mem::offset_of!(RimeApiTable, slots)
            + SLOT_COUNT * std::mem::size_of::<*const c_void>();
        if available < required {
            return Err(format!(
                "librime function table is too small: {available} bytes, need {required}"
            ));
        }
        // SAFETY: 上面已核对函数表覆盖全部 `SLOT_COUNT` 项；表是库内静态数据，装载后一直有效。
        let slots = unsafe { &(*table).slots };
        // SAFETY: 每一项的目标类型都与 `rime_api.h` 里对应入口的签名一致；函数指针与数据指针大小相同。
        unsafe {
            Ok(Self {
                setup: entry_at(slots, slot::SETUP)?,
                initialize: entry_at(slots, slot::INITIALIZE)?,
                finalize: entry_at(slots, slot::FINALIZE)?,
                start_maintenance: entry_at(slots, slot::START_MAINTENANCE)?,
                join_maintenance_thread: entry_at(slots, slot::JOIN_MAINTENANCE_THREAD)?,
                create_session: entry_at(slots, slot::CREATE_SESSION)?,
                destroy_session: entry_at(slots, slot::DESTROY_SESSION)?,
                process_key: entry_at(slots, slot::PROCESS_KEY)?,
                commit_composition: entry_at(slots, slot::COMMIT_COMPOSITION)?,
                clear_composition: entry_at(slots, slot::CLEAR_COMPOSITION)?,
                get_commit: entry_at(slots, slot::GET_COMMIT)?,
                free_commit: entry_at(slots, slot::FREE_COMMIT)?,
                get_context: entry_at(slots, slot::GET_CONTEXT)?,
                free_context: entry_at(slots, slot::FREE_CONTEXT)?,
                get_status: entry_at(slots, slot::GET_STATUS)?,
                free_status: entry_at(slots, slot::FREE_STATUS)?,
                set_option: entry_at(slots, slot::SET_OPTION)?,
                get_option: entry_at(slots, slot::GET_OPTION)?,
                select_schema: entry_at(slots, slot::SELECT_SCHEMA)?,
                schema_open: entry_at(slots, slot::SCHEMA_OPEN)?,
                config_close: entry_at(slots, slot::CONFIG_CLOSE)?,
                config_get_cstring: entry_at(slots, slot::CONFIG_GET_CSTRING)?,
                get_input: entry_at(slots, slot::GET_INPUT)?,
                get_caret_pos: entry_at(slots, slot::GET_CARET_POS)?,
                get_version: entry_at(slots, slot::GET_VERSION)?,
                select_candidate: entry_at(slots, slot::SELECT_CANDIDATE)?,
                delete_candidate: entry_at(slots, slot::DELETE_CANDIDATE)?,
                highlight_candidate: entry_at(slots, slot::HIGHLIGHT_CANDIDATE)?,
                candidate_list_from_index: entry_at(slots, slot::CANDIDATE_LIST_FROM_INDEX)?,
                candidate_list_next: entry_at(slots, slot::CANDIDATE_LIST_NEXT)?,
                candidate_list_end: entry_at(slots, slot::CANDIDATE_LIST_END)?,
            })
        }
    }
}

/// 取第 `index` 个入口并转成 `F`。
///
/// # Safety
/// `F` 必须是与 `rime_api.h` 里该入口签名一致的 `extern "C"` 函数指针类型。
#[allow(unsafe_code)]
unsafe fn entry_at<F: Copy>(
    slots: &[*const c_void; SLOT_COUNT],
    index: usize,
) -> Result<F, String> {
    assert_eq!(
        std::mem::size_of::<F>(),
        std::mem::size_of::<*const c_void>()
    );
    let pointer = slots[index];
    if pointer.is_null() {
        return Err(format!("librime function table entry {index} is null"));
    }
    // SAFETY: 调用方保证 `F` 与该入口的签名一致；大小相同已在上面断言。
    Ok(unsafe { std::mem::transmute_copy(&pointer) })
}
