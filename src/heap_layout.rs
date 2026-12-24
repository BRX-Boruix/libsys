//! 堆增长的**纯策略**：给定当前断点与请求布局，算出「新增区间应该从哪开始、到哪结束」。
//!
//! 为什么单独成模块：这段算术有一条**会咬人的不变量**（见 [`grow_plan`]），而它能在宿主上
//! 被完整测试——`allocator` 本体（`brk` 系统调用 + `#[global_allocator]`）只能在裸机目标编，
//! 宿主 `cargo test` 看不到它。把不变量搬到这里，才可能有一条**能在宿主变红**的断言。

/// 不小于 `v` 的最小 2 的幂（下限 4096：buddy 的最小块是 4 KiB）。
pub fn next_pow2(v: u64) -> u64 {
    let mut p = 4096u64;
    while p < v {
        // 上界保护：`ORDER = 32` 的 buddy 最大块是 2^32 字节；再大就不是堆能表达的需求了。
        if p >= (1u64 << 32) {
            return p;
        }
        p <<= 1;
    }
    p
}

/// 计算一次堆增长的计划：`(start, target)`。
///
/// **不变量（这是 2026-12-24 那条「尺寸悬崖」的根因）**：`buddy_system_allocator` 按 2 的幂
/// 对齐切块。`[start, target)` 里若不包含**一个起点对齐到 ≥ need 的 2 的幂**的 block，
/// 那么无论加多少区间，`need` 的请求都**永远**满足不了。
///
/// 实测现场（debug rtld）：请求 `need = 141852`、断点 `0x1000f7000`（4 KiB 对齐但不是 256 KiB
/// 对齐）、区间长 `286720` ⇒ 最多切出 128 KiB 块 < 141852 ⇒ 重试 4 次、白加 1.1 MB，然后 OOM。
/// 换 release rtld 时断点恰好落在能切 256 KiB 的位置，于是「看起来只是编小了一点就好了」。
///
/// 所以起点必须**先对齐到 `next_pow2(max(need, align))`**，再按它的两倍增长；
/// `[cur, start)` 的填充段永不登记（最多浪费一个块的对齐填充）。
pub fn grow_plan(cur: u64, need: u64, align: u64) -> (u64, u64) {
    let blk = next_pow2(need.max(align));
    let start = (cur + blk - 1) & !(blk - 1);
    let grow = (blk * 2).max(64 * 1024);
    (start, start + grow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_system_allocator::Heap;
    use core::alloc::Layout;

    #[test]
    fn next_pow2_rounds_up_to_a_block() {
        assert_eq!(next_pow2(1), 4096);
        assert_eq!(next_pow2(4096), 4096);
        assert_eq!(next_pow2(4097), 8192);
        assert_eq!(next_pow2(141_852), 262_144);
    }

    /// **真根因的复现**（数字全部来自实测的 `[libsys] OOM` 行）。
    ///
    /// 上半段断言「旧做法（只 4 KiB 对齐）切不出 141852 的块」——它红了说明复现模型变了；
    /// 下半段断言「新计划能切出」。两段合起来，这条 bug 就不会再靠 QEMU 撞。
    /// 测试专用的真实内存（**必须真实**：buddy 把空闲链表节点写在空闲块**内部**，
    /// 拿一个虚构的高地址去 `add_to_heap` 会直接访问违例——第一次写这条测试就踩了）。
    static mut ARENA: [u8; 4 * 1024 * 1024] = [0u8; 4 * 1024 * 1024];

    /// **真根因的复现**（数字全部来自实测的 `[libsys] OOM` 行）。
    ///
    /// 上半段断言「旧做法（只 4 KiB 对齐）切不出 141852 的块」，下半段断言「新计划能切出」。
    /// 两段合起来，这条「尺寸悬崖」就不再需要靠 QEMU 撞。
    #[test]
    fn misaligned_growth_cannot_serve_a_large_request() {
        let need = 141_852usize;
        let layout = Layout::from_size_align(need, 1).expect("layout");
        let grow = 286_720usize; // 实测区间长 = align_up(need * 2, 4 KiB)
        let blk = next_pow2(need as u64) as usize; // 262144

        // 取一块**按 256 KiB 对齐**的真实内存当竞技场。
        let arena = core::ptr::addr_of_mut!(ARENA) as usize;
        let base = (arena + blk - 1) & !(blk - 1);
        let _ = unsafe { &*core::ptr::addr_of!(ARENA) };

        // (a) 旧做法：起点只按 4 KiB 对齐（= base + 4096），正是实测那个「4 KiB 对齐但
        //     不是 256 KiB 对齐」的断点。
        let cur = (base + 4096) as u64;
        let mut old = Heap::<32>::empty();
        unsafe { old.add_to_heap(cur as usize, cur as usize + grow) };
        assert!(
            old.alloc(layout).is_err(),
            "旧做法本应切不出 141852 的块（这条红了说明复现模型变了，回去读实测）"
        );

        // (b) 新做法：起点对齐到 next_pow2(need)
        let (start, target) = grow_plan(cur, need as u64, 1);
        assert_eq!(start as usize, base + blk, "起点必须落到下一个 256 KiB 边界");
        let mut new = Heap::<32>::empty();
        unsafe { new.add_to_heap(start as usize, target as usize) };
        assert!(new.alloc(layout).is_ok(), "对齐起点后必须能切出该块");
    }
}
