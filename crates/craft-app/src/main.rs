//! Craft-rs 图形界面入口：只做 CLI 分发，应用装配与系统位于 `app` 模块。

use craft_app::app;
use craft_app::cli::{self, Command};

fn main() {
    match cli::parse_args(std::env::args().skip(1)) {
        Ok(Command::Gui {
            scene,
            replay,
            record_replay,
        }) => app::run_gui(scene, replay, record_replay),
        Ok(Command::AnimLab) => app::run_anim_lab(),
        Ok(Command::Help) => print!("{}", cli::USAGE),
        Err(e) => {
            eprintln!("参数错误: {e}\n\n{}", cli::USAGE);
            std::process::exit(2);
        }
    }
}
