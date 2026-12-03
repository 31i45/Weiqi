//! `weiqi profile`：打印本机战绩。

use anyhow::Result;
use weiqi_client::profile::Profile;

/// 执行 `weiqi profile`：打印本机战绩。
pub(crate) fn run_profile() -> Result<()> {
    let loaded = Profile::load();
    if let Some(warning) = &loaded.warning {
        eprintln!("warning: {warning}");
    }
    for line in loaded.profile.summary_lines() {
        println!("{line}");
    }
    Ok(())
}
