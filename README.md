# 网卡优先级（NetOrder）

用 CPUI（cpui 0.4.3 + cpui-desktop）写的 Windows 网卡优先级调整小工具，单 exe，无运行时依赖。

![网卡优先级界面](screenshot.png)

## 用法

1. 双击 `NetOrder.exe`（清单已声明 requireAdministrator，会弹出 UAC，点「是」）。
2. 列表按当前生效的接口跃点数从小到大排列，越靠上优先级越高。
3. 用每行右侧的 ▲ / ▼ 调整顺序，点「应用优先级」写入：
   - 按当前顺序依次写入接口跃点数 10、20、30……，并关闭「自动跃点」；
   - 写入前自动把原始设置备份到 `%APPDATA%\NetOrder\backup.json`（只在首次应用时写）。
4. 点「恢复原设置」按备份还原每张网卡的自动/手动跃点并删除备份。
5. 「刷新」重新读取系统当前状态。

## 实现说明

- 枚举：PowerShell `Get-NetAdapter` + `Get-NetIPInterface -AddressFamily IPv4` + `Get-NetIPAddress`，输出 UTF-8 JSON 回读。
- 写入：`Set-NetIPInterface -AddressFamily IPv4 -AutomaticMetric Disabled -InterfaceMetric N`。
- 后台线程执行 PowerShell，UI 不卡；单实例（再次启动会把已有窗口拉到前台）。
- 设置环境变量 `NETORDER_DEMO=1` 可用内置示例网卡预览界面（不调用 PowerShell）。

## 从源码构建

需要 Rust 1.89+：

- Windows 本机：`cargo build --release`（需 `x86_64-w64-mingw32-windres` 在 PATH，MSYS2 提供）。
- Linux 交叉编译：`rustup target add x86_64-pc-windows-gnu`，`apt install mingw-w64`，然后 `cargo build --target x86_64-pc-windows-gnu --release`，产物在 `target/x86_64-pc-windows-gnu/release/netorder.exe`。
- 依赖镜像：`~/.cargo/config.toml` 配 `sparse+https://rsproxy.cn/index/`。
