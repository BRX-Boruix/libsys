//! 内存（MEMORY 域）薄封装。

use crate::error::Error;
use crate::nr::{
    MEM_MAP_SHARED, SYS_MEMORY_GROW, SYS_MEMORY_MAP, SYS_MEMORY_PROTECT, SYS_MEMORY_QUERY,
    SYS_MEMORY_UNMAP,
};

/// mmap 的 prot 位（3P4-4）。**与内核 mm::user_space 的编号同一事实**（两侧互指）。
pub const PROT_READ: u64 = crate::abi_generated::PROT_READ;
pub const PROT_WRITE: u64 = crate::abi_generated::PROT_WRITE;
pub const PROT_EXEC: u64 = crate::abi_generated::PROT_EXEC;
/// 显式请求「读 + 写」（3 = READ|WRITE）。**要 RW 就传它**。
///
/// 注意：`prot == 0` 现在是 POSIX 的 **PROT_NONE**（存在但不可访问，登记项⑥），
/// **不再是**「默认 RW」——此前传 0 表示 RW 的历史语义已废。
pub const PROT_DEFAULT: u64 = crate::abi_generated::PROT_DEFAULT;

/// `mmap(size)`：预留一段按需分页区（默认权限 RW），返回起始地址。
pub fn mmap(size: u64) -> Result<u64, Error> {
    // **显式传 PROT_DEFAULT**：登记项⑥ 之后 `prot == 0` 是 PROT_NONE，
    // 若仍传 0，调用方拿到的是**不可访问**的映射（本函数承诺的是 RW）。
    crate::syscall::call(SYS_MEMORY_MAP, [size, 0, 0, PROT_DEFAULT, 0, 0])
}

/// `mmap_file(fd, offset, size, prot) -> vaddr`：**文件映射**（A1，只读）。
///
/// 内核 ABI（`SYS_MEMORY_MAP` 的扩展位；`SyscallFrame` 只捕获 a1..a5，故偏移走 a3）：
///   a1 = size　a2 = 0（非 shm）　a3 = 文件偏移（须 4KiB 对齐）
///   a4 = prot　a5 = fd（非 0 触发文件分支）
///
/// **语义**：页由内核文件页缓存持有，跨映射（含跨进程）复用同一批物理帧；
/// 调用方**不拥有**这些帧，`munmap` 只清 PTE。
///
/// **只读**：`prot` 含写位时内核如实返回 `NotSupported`——要可写语义需要 COW，
/// 那是下一阶段（A2 的写段仍走匿名拷贝）。
pub fn mmap_file(fd: u64, offset: u64, size: u64, prot: u64) -> Result<u64, Error> {
    crate::syscall::call(SYS_MEMORY_MAP, [size, 0, offset, prot, fd, 0])
}

/// `mmap_fixed(addr, size, prot)`：在**指定地址**预留匿名按需分页区（A2-α）。
///
/// 编码：`a2 = (1 << 62) | addr`（bit62 = FIXED，低位地址掩码 `0x0000_FFFF_FFFF_F000`）。
/// **为什么不用低位**：`a2` 的 bit0 是 `MEM_MAP_SHARED`，复用低位会让请求串进 shm 分支。
///
/// 页按需补（present=0），与 `mmap_prot` 同语义；区别只是地址由调用方给定。
/// 与已有映射相交时内核如实 `NoSpace`，**绝不覆盖**。
pub fn mmap_fixed(addr: u64, size: u64, prot: u64) -> Result<u64, Error> {
    crate::syscall::call(SYS_MEMORY_MAP, [size, (1u64 << 62) | (addr & 0x0000_FFFF_FFFF_F000), 0, prot, 0, 0])
}

/// `mmap_file_fixed(fd, offset, size, prot, addr)`：文件映射到**指定地址**（A2-1）。
///
/// 只读：`prot` 含写位时内核如实 `NotSupported`（写语义需要 COW）。
/// 帧归内核文件页缓存，跨映射共享；与已有映射相交时 `NoSpace`。
pub fn mmap_file_fixed(fd: u64, offset: u64, size: u64, prot: u64, addr: u64) -> Result<u64, Error> {
    crate::syscall::call(SYS_MEMORY_MAP, [size, (1u64 << 62) | (addr & 0x0000_FFFF_FFFF_F000), offset, prot, fd, 0])
}

/// `mmap_prot(size, prot)`：带权限的匿名映射（3P4-4）。
///
/// W^X 由内核**单点**拒绝（写+执行同页 → InvalidParam）；本层不预检——让拒绝来自权威处，
/// 避免策略在两处漂移（S13）。
pub fn mmap_prot(size: u64, prot: u64) -> Result<u64, Error> {
    crate::syscall::call(SYS_MEMORY_MAP, [size, 0, 0, prot, 0, 0])
}

/// `mprotect(addr, len, prot)`：修改已映射内存权限（MEMORY 域 0x25，3P4-5）。
///
/// W^X 由内核**单点**拒绝（写+执行同页 → InvalidParam），本层不预检（S13）。
/// `prot == 0`（POSIX PROT_NONE）**已支持**（登记项⑥）：内核把映射保留为
/// present 但不带 user 位 ⇒ 用户态任何访问触发保护性 #PF（SIGSEGV）。
pub fn mprotect(addr: u64, len: u64, prot: u64) -> Result<(), Error> {
    crate::syscall::call(SYS_MEMORY_PROTECT, [addr, len, prot, 0, 0, 0]).map(|_| ())
}

/// `shm_map(id, size) -> vaddr`：把既有共享内存对象映射进本进程（ADR-014
/// §4.2，旧 `SYS_SHM_MAP` 合并到 `memory_map` 的 `shared_id` 参数）。
///
/// `#[allow(dead_code)]`：作为 libsys 对外公开的共享内存 API（ADR-014 §4.2），
/// 当前尚无内部调用方，保留供未来用户程序使用（与 mmap/munmap/brk 同属
/// MEMORY 域薄封装）。
#[allow(dead_code)]
pub fn shm_map(id: u64, size: u64) -> Result<u64, Error> {
    crate::syscall::call(SYS_MEMORY_MAP, [size, 0, id, 0, 0, 0])
}

/// `shm_create(size) -> vaddr`：新建共享内存对象并映射（ADR-014 §4.2，旧
/// `SYS_SHM_CREATE` 合并到 `memory_map` 的 `MEM_MAP_SHARED` 标志），返回映射
/// 起始虚拟地址。
///
/// `#[allow(dead_code)]`：同 [`shm_map`]，对外公开的共享内存 API，暂无内部
/// 调用方，保留供未来使用。
#[allow(dead_code)]
pub fn shm_create(size: u64) -> Result<u64, Error> {
    crate::syscall::call(SYS_MEMORY_MAP, [size, MEM_MAP_SHARED, 0, 0, 0, 0])
}

/// `memory_query(addr) -> 位图`：查询 `addr` 所在 4KB 页的**页表真值**（KM2 / `SYS_MEMORY_QUERY` 0x22）。
///
/// 位图 `0` = 未映射（含 demand 区已声明但未触碰——查询**只读页表，绝不触发补页**）；
/// 否则为 `nr::MEMQ_PRESENT | [MEMQ_USER] | [MEMQ_WRITABLE]`。
///
/// **为什么补这一层**：内核 `sys_memory_query` 与 `nr::SYS_MEMORY_QUERY`/`MEMQ_*` 早就在，
/// 但 libc 侧没有 C ABI 出口，用户程序只能自己写 `int 0x80`（本仓的夹具当时就是这么做的）。
/// 那是**可达性缺口**，不是缺功能。
pub fn query(addr: u64) -> Result<u64, Error> {
    let mut out: u64 = 0;
    let out_ptr = &mut out as *mut u64 as u64;
    crate::syscall::call(SYS_MEMORY_QUERY, [addr, out_ptr, 0, 0, 0, 0])?;
    Ok(out)
}

/// `munmap(addr, size)`：释放 `mmap` 返回的匿名或共享虚拟地址区间。
///
/// `addr` 与 `size` 必须均为 4KiB 的整数倍，且完整区间必须属于单个仍存在的
/// 匿名/共享映射；零长度、跨区间、重复释放与非 mmap 区域均返回内核错误。
pub fn munmap(addr: u64, size: u64) -> Result<(), Error> {
    crate::syscall::call(SYS_MEMORY_UNMAP, [addr, size, 0, 0, 0, 0]).map(|_| ())
}

/// `brk(new)`：调整堆断点（0 = 查询），返回新断点。
pub fn brk(new_break: u64) -> Result<u64, Error> {
    crate::syscall::call(SYS_MEMORY_GROW, [new_break, 0, 0, 0, 0, 0])
}
