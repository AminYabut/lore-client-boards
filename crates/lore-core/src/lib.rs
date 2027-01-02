mod application_links;
// 预览格式白名单、读取上限及路径校验。
#[allow(dead_code)]
mod asset_preview;
mod atomic_file;
// 自定义配色方案校验、解析与磁盘管理。
#[allow(dead_code)]
pub mod color_schemes;
pub mod coord_channel;
pub mod coord_server;
pub mod dev_digest;
// 只导出历史读取接口和经过白名单校验的操作入口，底层领域模块保持私有。
#[allow(dead_code, unused_variables)]
mod lore_adapter;
pub use lore_adapter::native;
pub use lore_adapter::reader;
pub mod merge_hunk_engine;
mod revision_author_cache;
pub mod task_board;

/// 在进程第一次打开 Lore Store 前应用此设置。固定版本在首次读取时缓存保留策略，
/// 延迟修改会使客户端在调用间仍持有锁，阻塞命令行访问。
pub(crate) fn initialize_lore() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        #[cfg(not(test))]
        // SAFETY: 仅在应用首次初始化 Lore Store 前执行一次。
        std::env::set_var("LORE_STORE_RETAIN", "1");
        // 控制 Lore 后台工作线程上限，减少每线程栈与分配器 arena 常驻占用，同时保证本地扫描与同步吞吐。
        let limit = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 4))
            .unwrap_or(4);
        let _ = lore::set_thread_limit(limit);
    });
}

/// Flushes all pending guarded Lore store write-back tasks to disk without shutting down the library.
pub async fn flush_lore_stores() {
    crate::lore_adapter::coord_bridge::flush_guarded_tasks().await;
}

/// Cleanly drains and shuts down the Lore library before standalone CLI/daemon exit.
pub fn shutdown_lore() {
    let _ = lore::shutdown();
}
