//! `craft-app` 图形界面命令行入口（GUI / 兵种动作回归台）。
//!
//! 无头模拟与指令回归台已拆分至独立工具 crate `craft-tools`，不依赖 Bevy / 渲染层。

use std::path::PathBuf;

pub const USAGE: &str = "\
Craft-rs 图形界面用法：
  craft-app [图形界面选项]     启动图形界面（默认内嵌演示会战）
  craft-app --anim-lab         启动兵种动作回归台（单兵动作查看/回归）

图形界面选项：
  --anim-lab                启动兵种动作回归台：Q/E 切兵种，A/D 旋转镜头，1-6 播放待机/移动/转向/攻击/冲锋/技能
  --scene <FILE>            加载 RON 场景（缺省使用内嵌演示会战）
  --replay <FILE>           加载 RON 回放日志，在对应 tick 应用指令
  --record-replay <FILE>    将选区指令录制为 RON 回放日志（含选中单位 id）
  -h, --help                显示本帮助

无头模拟与指令回归台请使用 craft-tools：
  craft-tools --headless --scene <FILE> [选项]
  craft-tools --command-lab [选项]
";

/// 解析后的图形界面命令行动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Gui {
        scene: Option<PathBuf>,
        replay: Option<PathBuf>,
        record_replay: Option<PathBuf>,
    },
    /// 独立兵种动作回归台（不启动战斗模拟）。
    AnimLab,
    Help,
}

/// 解析参数序列（不含程序名）。
pub fn parse_args<I>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = String>,
{
    let args: Vec<String> = args.into_iter().collect();
    if args.is_empty() {
        return Ok(Command::Gui {
            scene: None,
            replay: None,
            record_replay: None,
        });
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(Command::Help);
    }

    let mut anim_lab = false;
    let mut scene: Option<PathBuf> = None;
    let mut replay: Option<PathBuf> = None;
    let mut record_replay: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let mut take_value = |name: &str| -> Result<String, String> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("参数 {name} 缺少取值"))
        };
        match arg.as_str() {
            "--anim-lab" => anim_lab = true,
            "--scene" => scene = Some(PathBuf::from(take_value("--scene")?)),
            "--replay" => replay = Some(PathBuf::from(take_value("--replay")?)),
            "--record-replay" => {
                record_replay = Some(PathBuf::from(take_value("--record-replay")?));
            }
            other => {
                return Err(format!(
                    "未知参数 `{other}`（无头模式/指令回归台请使用 craft-tools）"
                ));
            }
        }
        i += 1;
    }

    if anim_lab {
        if scene.is_some() || replay.is_some() || record_replay.is_some() {
            return Err("--anim-lab 不能与 --scene / --replay / --record-replay 同时使用".into());
        }
        return Ok(Command::AnimLab);
    }
    Ok(Command::Gui {
        scene,
        replay,
        record_replay,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn parses_gui_by_default_and_anim_lab() {
        assert_eq!(
            parse_args(s(&[])),
            Ok(Command::Gui {
                scene: None,
                replay: None,
                record_replay: None,
            })
        );
        assert_eq!(
            parse_args(s(&["--scene", "scenes/alpha_100k.ron"])),
            Ok(Command::Gui {
                scene: Some(PathBuf::from("scenes/alpha_100k.ron")),
                replay: None,
                record_replay: None,
            })
        );
        assert_eq!(
            parse_args(s(&[
                "--scene",
                "scenes/alpha_100k.ron",
                "--replay",
                "in.ron",
                "--record-replay",
                "out.ron",
            ])),
            Ok(Command::Gui {
                scene: Some(PathBuf::from("scenes/alpha_100k.ron")),
                replay: Some(PathBuf::from("in.ron")),
                record_replay: Some(PathBuf::from("out.ron")),
            })
        );
        assert_eq!(parse_args(s(&["--anim-lab"])), Ok(Command::AnimLab));
        assert_eq!(parse_args(s(&["--help"])), Ok(Command::Help));
        assert_eq!(parse_args(s(&["-h"])), Ok(Command::Help));
    }

    #[test]
    fn rejects_invalid_or_headless_arguments() {
        assert!(parse_args(s(&["--anim-lab", "--scene", "a.ron"])).is_err());
        assert!(parse_args(s(&["--scene"])).is_err());
        assert!(parse_args(s(&["--bogus"])).is_err());
        assert!(parse_args(s(&["--headless", "--scene", "a.ron"])).is_err());
        assert!(parse_args(s(&["--command-lab"])).is_err());
    }
}
