//! POSIX 风格 argv 的**单点定义**（C 与 Rust 用户程序共用）。
//!
//! # 为什么需要这一层
//!
//! 入口块交付的是 mini-ABI：`argc ∈ {0,1}`，`argv[0]` = **整条命令行字符串**
//! （见 [`crate::cmdline`]）。而 POSIX 程序要的是「`argv[0]` = 程序名，
//! `argv[1..]` = 拆词后的参数」。
//!
//! 这份转译此前**存在两份**：
//! - C 侧：`csrc/user_main_argv.c` 自己合成（读 AT_EXECFN + 拆词）；
//! - Rust 侧：**根本没有**——实测 Rust 程序（`boruix_std` 门面）在无参数时拿到
//!   `argc=0`，而同一个程序用 C 写就是 `argc=1 + argv[0]=程序名`。
//!
//! 两套语义对 `std::env::args()` 是致命的：std 移植的第一天就会踩。
//! 故把规则收成本模块**一处**，两侧都调它（C 经 [`__boruix_posix_argv`]）。
//!
//! # 规则（单点，任何一侧不得另写）
//!
//! 1. `argv[0]` = AT_EXECFN（可执行文件名）；取不到时用字面量 [`DEFAULT_PROG_NAME`]；
//! 2. `argv[1..]` = 入口块 `argv[0]` 那条命令行按空白拆词（[`crate::split_words`]）；
//! 3. `argc` = 1 + 词数（**无命令行时 argc = 1**，不是 0——POSIX 程序恒有 argv[0]）；
//! 4. 条数超过 [`ARGV_MAX`] **如实失败**，绝不静默截断（S09）。
//!
//! # 诚实的边界
//!
//! 不处理引号与转义：本系统的命令行引号语义尚未定义（见 `user_main_argv.c` 的旧说明）。
//! 引号语义定下来时，改的是 [`crate::split_words`] 这一个点，两侧同时生效。

use crate::cmdline::Words;

/// 取不到 AT_EXECFN 时的程序名兜底值。
///
/// 为什么是字面量而不是空串：POSIX 程序的 `argv[0]` 恒存在，空串会让
/// `program_invocation_name` 一类用法拿到「空程序名」并打印出空行。
pub const DEFAULT_PROG_NAME: &[u8] = b"prog";

/// POSIX argv 的条数上限（含 `argv[0]`）。
///
/// 与 C 桥历史值一致（原 `BX_MAX_ARGS = 64`）。上限存在的理由是**栈上缓冲**：
/// 两侧都用固定缓冲装指针数组，无堆分配。超过即如实失败，不截断。
pub const ARGV_MAX: usize = 64;

/// 一次 POSIX argv 的视图：程序名 + 参数词序列（零拷贝）。
pub struct PosixArgv<'a> {
    /// `argv[0]`：程序名（AT_EXECFN，或 [`DEFAULT_PROG_NAME`]）。
    pub prog: &'a [u8],
    /// `argv[1..]`：命令行拆词结果。
    pub words: Words<'a>,
}

impl<'a> PosixArgv<'a> {
    /// 按 POSIX 顺序迭代全部 argv 项（先 `argv[0]`，再各参数）。
    pub fn iter(&self) -> PosixArgvIter<'a> {
        PosixArgvIter {
            prog: Some(self.prog),
            words: self.words,
        }
    }

    /// argv 条数（1 + 词数）。
    pub fn len(&self) -> usize {
        1 + self.words.clone().count()
    }

    /// 恒有 `argv[0]`，故恒为 `false`（clippy 对 `len` 的配套要求，语义如实）。
    pub fn is_empty(&self) -> bool {
        false
    }
}

/// [`PosixArgv::iter`] 的迭代器。
pub struct PosixArgvIter<'a> {
    prog: Option<&'a [u8]>,
    words: Words<'a>,
}

impl<'a> Iterator for PosixArgvIter<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(p) = self.prog.take() {
            return Some(p);
        }
        self.words.next()
    }
}

/// 从入口块合成 POSIX argv（**唯一实现**；C 与 Rust 都走这里）。
///
/// 零拷贝：指针直接指进入口栈上的 AT_EXECFN 字符串与命令行字符串——两者在
/// 进程存活期内始终有效，故返回值可标 `'a`（调用方按进程生命周期选定）。
///
/// # Safety
///
/// 同 [`crate::cmdline`]：`argc`/`argv` 必须是 `_start` 收到的那一份入口块。
pub unsafe fn posix_argv<'a>(argc: isize, argv: *const *const u8) -> PosixArgv<'a> {
    // SAFETY: 由调用方保证入口块有效；两个读取器各自带扫描上界，越界前即放弃。
    let prog = unsafe { crate::execfn::<'a>(argc, argv) }.unwrap_or(DEFAULT_PROG_NAME);
    let line = unsafe { crate::cmdline::<'a>(argc, argv) }.unwrap_or(b"");
    PosixArgv {
        prog,
        words: crate::split_words(line),
    }
}

/// C ABI 版：把 POSIX argv 落成 **C 字符串数组**（供 `csrc/user_main_argv.c` 调用）。
///
/// 与 Rust 侧 [`posix_argv`] **同一个实现**——本函数只负责「拷进可写缓冲并补 NUL」
/// 这件机械事，规则不在这里。
///
/// 布局：`out[0..n]` 各指向 `buf` 内的一段 NUL 结尾字符串，`out[n] = NULL`。
///
/// 返回 `n`（含 `argv[0]`）；缓冲不足返回 **-1**（如实失败，绝不截断成「看着像成功」）。
///
/// # Safety
///
/// - `argv`/`argc`：入口块原样；
/// - `out`：可写 `out_cap` 个 `*mut u8`；
/// - `buf`：可写 `buf_cap` 字节；
/// - `out`、`buf` 不得与入口块重叠（调用方用独立静态缓冲）。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __boruix_posix_argv(
    argc: isize,
    argv: *const *const u8,
    out: *mut *mut u8,
    out_cap: usize,
    buf: *mut u8,
    buf_cap: usize,
) -> isize {
    if out.is_null() || buf.is_null() {
        return -1;
    }
    // SAFETY: 由调用方保证两个入口参数有效（见函数级 Safety）。
    let pa = unsafe { posix_argv(argc, argv) };
    let mut n = 0usize;
    let mut used = 0usize;

    let mut emit = |bytes: &[u8]| -> bool {
        // 需要 len+1 字节（含 NUL）与一个指针槽（末尾还要留 NULL 槽）。
        if n + 1 >= out_cap || used + bytes.len() + 1 > buf_cap {
            return false;
        }
        // SAFETY: 已按容量校验：buf+used 起有 len+1 字节可写，out+n 有效。
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.add(used), bytes.len());
            *buf.add(used + bytes.len()) = 0;
            *out.add(n) = buf.add(used);
        }
        used += bytes.len() + 1;
        n += 1;
        true
    };

    if !emit(pa.prog) {
        return -1;
    }
    for w in pa.words {
        if !emit(w) {
            return -1;
        }
    }
    // SAFETY: n < out_cap 由上一条 emit 的容量校验保证。
    unsafe { *out.add(n) = core::ptr::null_mut() };
    n as isize
}


#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    /// 构造 ABI v2 入口块，返回 `(words, argc)`。
    /// 布局：[argc] ++ argv[0] ++ [NULL] ++ envp ++ [NULL] ++ auxv 对 ++ [AT_NULL, 0]。
    fn entry(argc: isize, cmdline: &[u8], exec: Option<&[u8]>) -> Vec<*const u8> {
        let mut words: Vec<*const u8> = Vec::new();
        words.push(argc as usize as *const u8);
        if argc == 1 {
            words.push(cmdline.as_ptr());
        }
        words.push(core::ptr::null());
        words.push(core::ptr::null()); // envp 终结
        if let Some(e) = exec {
            words.push(crate::auxv::AT_EXECFN as usize as *const u8);
            words.push(e.as_ptr() as u64 as usize as *const u8);
        }
        words.push(crate::auxv::AT_NULL as usize as *const u8);
        words.push(core::ptr::null());
        words
    }

    /// 取 Rust 视图（`argv0` + 各参数），用于断言。
    fn rust_view(argc: isize, cmd: &[u8], exec: Option<&[u8]>) -> Vec<Vec<u8>> {
        let words = entry(argc, cmd, exec);
        let argv = unsafe { words.as_ptr().add(1) };
        let pa = unsafe { posix_argv(argc, argv) };
        pa.iter().map(|s| s.to_vec()).collect()
    }

    /// 取 C ABI 视图（指针数组 + 可写缓冲）。
    fn c_view(argc: isize, cmd: &[u8], exec: Option<&[u8]>, cap: usize)
              -> (isize, Vec<Vec<u8>>) {
        let words = entry(argc, cmd, exec);
        let argv = unsafe { words.as_ptr().add(1) };
        let mut out: Vec<*mut u8> = vec![core::ptr::null_mut(); cap];
        let mut buf = [0u8; 512];
        let n = unsafe {
            __boruix_posix_argv(argc, argv, out.as_mut_ptr(), out.len(),
                                buf.as_mut_ptr(), buf.len())
        };
        if n < 0 {
            return (n, Vec::new());
        }
        let mut got = Vec::new();
        for i in 0..n as usize {
            let p = out[i];
            let mut len = 0usize;
            while unsafe { *p.add(len) } != 0 {
                len += 1;
            }
            got.push(unsafe { core::slice::from_raw_parts(p, len) }.to_vec());
        }
        (n, got)
    }

    /// **契约核心**：argv[0] = 程序名（AT_EXECFN），其后是拆词后的参数。
    #[test]
    fn posix_argv_starts_with_program_name_then_words() {
        let got = rust_view(1, b"alpha  beta\tgamma\0", Some(b"hello\0"));
        assert_eq!(got.len(), 4, "argv0 + 3 个参数");
        assert_eq!(got[0], b"hello");
        assert_eq!(got[1], b"alpha");
        assert_eq!(got[2], b"beta");
        assert_eq!(got[3], b"gamma");
    }

    /// 无命令行时 **argc = 1**（POSIX 程序恒有 argv[0]），不是 0。
    /// 这正是 C 与 Rust 此前不一致的那一处（Rust 给 0）。
    #[test]
    fn posix_argv_without_cmdline_still_has_argv0() {
        let got = rust_view(0, b"", Some(b"prog0\0"));
        assert_eq!(got, vec![b"prog0".to_vec()]);
    }

    /// 取不到 AT_EXECFN 时用字面量兜底——**不回落成 argv[0]**（那会把整条命令行
    /// 当程序名交给 `program_invocation_name` 一类用法）。
    #[test]
    fn posix_argv_falls_back_to_literal_when_execfn_missing() {
        let got = rust_view(1, b"aa\0", None);
        assert_eq!(got[0], DEFAULT_PROG_NAME);
        assert_eq!(got[1], b"aa");
    }

    /// C ABI 版与 Rust 版**逐字段相同**：这是「两侧语义一致」的宿主侧锚点。
    #[test]
    fn c_abi_matches_rust_view() {
        let (n, c) = c_view(1, b"one two three\0", Some(b"tool\0"), ARGV_MAX + 1);
        assert_eq!(n, 4);
        assert_eq!(c, rust_view(1, b"one two three\0", Some(b"tool\0")));
    }

    /// 缓冲不足必须**如实失败**（-1），绝不截断成「看着像成功」。
    #[test]
    fn c_abi_reports_failure_when_buffers_too_small() {
        let (n, _) = c_view(1, b"one two three\0", Some(b"tool\0"), 2);
        assert_eq!(n, -1);
    }

    /// `len()` 与迭代结果一致（防止两个视图各自数数）。
    #[test]
    fn len_matches_iter_count() {
        let words = entry(1, b"a b\0", Some(b"p\0"));
        let argv = unsafe { words.as_ptr().add(1) };
        let pa = unsafe { posix_argv(1, argv) };
        assert_eq!(pa.len(), pa.iter().count());
        assert_eq!(pa.len(), 3);
    }
}
