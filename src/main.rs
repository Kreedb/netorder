#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{SystemTime, UNIX_EPOCH};

use cpui::{Align, App, AppControl, Bitmap, Color, IconName, Options, Theme, Ui, Waker, Window};
use cpui_desktop::{Acquired, SingleInstance};
use serde_json::{Value, json};

const APP_ID: &str = "com.lingxi.netorder";


#[derive(Clone, Debug)]
struct Nic {
    index: u32,
    name: String,
    desc: String,
    status: String,
    ip: String,
    metric: i64,
    auto: bool,
}

enum Msg {
    Loaded(Result<(bool, Vec<Nic>), String>),
    Applied(Result<(), String>),
    Restored(Result<(), String>),
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Ok,
    Err,
}

enum Action {
    Up(usize),
    Down(usize),
    Refresh,
    Apply,
    Restore,
}

struct State {
    instance: Option<SingleInstance>,
    seen_window: bool,
    nics: Vec<Nic>,
    elevated: bool,
    started: bool,
    busy: bool,
    changed: bool,
    has_backup: bool,
    demo: bool,
    got_data: bool,
    msg: Option<(Tone, String)>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    waker: Option<Waker>,
}

fn is_demo() -> bool {
    std::env::var_os("NETORDER_DEMO").is_some()
}

fn demo_nics() -> Vec<Nic> {
    let mut n = vec![
        Nic {
            index: 12,
            name: "WLAN".into(),
            desc: "Intel(R) Wi-Fi 6E AX211 160MHz".into(),
            status: "Up".into(),
            ip: "192.168.1.24".into(),
            metric: 35,
            auto: true,
        },
        Nic {
            index: 8,
            name: "以太网".into(),
            desc: "Realtek Gaming 2.5GbE Family Controller".into(),
            status: "Disconnected".into(),
            ip: "".into(),
            metric: 25,
            auto: true,
        },
        Nic {
            index: 21,
            name: "以太网 3".into(),
            desc: "ASIX USB to Gigabit Ethernet Adapter".into(),
            status: "Up".into(),
            ip: "10.8.0.5".into(),
            metric: 45,
            auto: false,
        },
    ];
    n.sort_by_key(|x| (x.metric, x.index));
    n
}

fn backup_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("NetOrder").join("backup.json")
}

fn write_backup(nics: &[Nic]) -> Result<(), String> {
    let path = backup_path();
    if path.exists() {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("创建配置目录失败：{e}"))?;
    }
    let arr: Vec<Value> = nics
        .iter()
        .map(|n| json!({ "index": n.index, "name": n.name, "auto": n.auto, "metric": n.metric }))
        .collect();
    std::fs::write(&path, serde_json::to_string(&arr).unwrap_or_default())
        .map_err(|e| format!("写入备份失败：{e}"))
}

fn query_script() -> &'static str {
    r#"$elev = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
$ipmap = @{}
Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | ForEach-Object { $ipmap[[int]$_.InterfaceIndex] = [string]$_.IPAddress }
$rows = @()
Get-NetAdapter -ErrorAction SilentlyContinue | ForEach-Object {
  $ad = $_
  $idx = [int]$ad.ifIndex
  $ip = Get-NetIPInterface -AddressFamily IPv4 -InterfaceIndex $idx -ErrorAction SilentlyContinue
  if ($ip) {
    $auto = ("$($ip.AutomaticMetric)" -match '^(1|Enabled|True)$')
    $rows += [pscustomobject]@{
      index = $idx
      name = [string]$ad.Name
      desc = [string]$ad.InterfaceDescription
      status = [string]$ad.Status
      metric = [int]$ip.InterfaceMetric
      auto = $auto
      ip = [string]$ipmap[$idx]
    }
  }
}
$res = ([pscustomobject]@{ elevated = [bool]$elev; nics = @($rows) } | ConvertTo-Json -Compress -Depth 5)"#
}

fn apply_script(nics: &[Nic]) -> String {
    let pairs: Vec<(u32, i64)> = nics
        .iter()
        .enumerate()
        .map(|(i, n)| (n.index, 10 * (i as i64 + 1)))
        .collect();
    let mut s = String::from("$items = @(\n");
    for (i, (idx, m)) in pairs.iter().enumerate() {
        let comma = if i + 1 < pairs.len() { "," } else { "" };
        s.push_str(&format!("  @{{ i = {idx}; m = {m} }}{comma}\n"));
    }
    s.push_str(
        ")\nforeach ($x in $items) {\n  Set-NetIPInterface -AddressFamily IPv4 -InterfaceIndex $x.i -AutomaticMetric Disabled -InterfaceMetric $x.m | Out-Null\n}\n$res = 'OK'\n",
    );
    s
}

fn restore_script(text: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("备份文件已损坏：{e}"))?;
    let arr = v.as_array().cloned().unwrap_or_default();
    if arr.is_empty() {
        return Err("备份文件为空".into());
    }
    let mut s = String::from("$items = @(\n");
    for (i, o) in arr.iter().enumerate() {
        let idx = o.get("index").and_then(|x| x.as_u64()).unwrap_or(0);
        let name = o
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .replace('\'', "''");
        let auto = if o.get("auto").and_then(|x| x.as_bool()).unwrap_or(false) {
            "$true"
        } else {
            "$false"
        };
        let metric = o.get("metric").and_then(|x| x.as_i64()).unwrap_or(0);
        let comma = if i + 1 < arr.len() { "," } else { "" };
        s.push_str(&format!(
            "  @{{ i = {idx}; n = '{name}'; a = {auto}; m = {metric} }}{comma}\n"
        ));
    }
    s.push_str(
        ")\nforeach ($x in $items) {\n  $ip = Get-NetIPInterface -AddressFamily IPv4 -InterfaceIndex $x.i -ErrorAction SilentlyContinue\n  if (-not $ip -and $x.n) { $ip = Get-NetIPInterface -AddressFamily IPv4 -InterfaceAlias $x.n -ErrorAction SilentlyContinue }\n  if ($ip) {\n    if ($x.a) { $ip | Set-NetIPInterface -AutomaticMetric Enabled -ErrorAction SilentlyContinue | Out-Null }\n    else { $ip | Set-NetIPInterface -AutomaticMetric Disabled -InterfaceMetric $x.m -ErrorAction SilentlyContinue | Out-Null }\n  }\n}\n$res = 'OK'\n",
    );
    Ok(s)
}

fn run_ps(script: &str) -> Result<String, String> {
    let dir = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let uniq = format!("netorder-{}-{nanos}", std::process::id());
    let script_path = dir.join(format!("{uniq}.ps1"));
    let out_path = dir.join(format!("{uniq}.out"));
    let wrapped = format!(
        "$ErrorActionPreference = 'Stop'\ntry {{\n{script}\n}} catch {{\n  [System.IO.File]::WriteAllText($env:NETORDER_OUT, ('ERR: ' + $_.Exception.Message), [System.Text.UTF8Encoding]::new($false))\n  exit 1\n}}\n[System.IO.File]::WriteAllText($env:NETORDER_OUT, [string]$res, [System.Text.UTF8Encoding]::new($false))\n"
    );
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(wrapped.as_bytes());
    std::fs::write(&script_path, &bytes).map_err(|e| format!("写入临时脚本失败：{e}"))?;
    let mut cmd = std::process::Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
    ])
    .arg(&script_path)
    .env("NETORDER_OUT", &out_path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd.output();
    let _ = std::fs::remove_file(&script_path);
    let body = std::fs::read(&out_path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).trim().to_string())
        .unwrap_or_default();
    let _ = std::fs::remove_file(&out_path);
    match output {
        Ok(o) => {
            let ok = o.status.success() && !body.starts_with("ERR: ");
            if ok {
                Ok(body)
            } else if !body.is_empty() {
                let msg = body.strip_prefix("ERR: ").unwrap_or(&body).trim().to_string();
                Err(one_line(&msg))
            } else {
                let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
                Err(if e.is_empty() {
                    format!("PowerShell 退出码 {}", o.status.code().unwrap_or(-1))
                } else {
                    one_line(&e)
                })
            }
        }
        Err(e) => Err(format!("无法启动 PowerShell：{e}")),
    }
}

fn one_line(s: &str) -> String {
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("未知错误")
        .to_string();
    if line.chars().count() > 160 {
        let cut: String = line.chars().take(160).collect();
        format!("{cut}…")
    } else {
        line
    }
}

fn run_query() -> Result<(bool, Vec<Nic>), String> {
    let text = run_ps(query_script())?;
    parse_query(&text)
}

fn parse_query(text: &str) -> Result<(bool, Vec<Nic>), String> {
    let v: Value =
        serde_json::from_str(text.trim()).map_err(|e| format!("解析网卡数据失败：{e}"))?;
    let elevated = v.get("elevated").and_then(|x| x.as_bool()).unwrap_or(false);
    let mut nics = Vec::new();
    let list = match v.get("nics") {
        Some(Value::Array(a)) => a.clone(),
        Some(o @ Value::Object(_)) => vec![o.clone()],
        _ => Vec::new(),
    };
    for o in list {
        nics.push(Nic {
            index: o.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
            name: o.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            desc: o.get("desc").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            status: o.get("status").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            ip: o.get("ip").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            metric: o.get("metric").and_then(|x| x.as_i64()).unwrap_or(0),
            auto: o.get("auto").and_then(|x| x.as_bool()).unwrap_or(false),
        });
    }
    nics.sort_by_key(|n| (n.metric, n.index));
    Ok((elevated, nics))
}

impl State {
    fn spawn<F>(&self, f: F)
    where
        F: FnOnce() -> Msg + Send + 'static,
    {
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let msg = f();
            let _ = tx.send(msg);
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    fn start_load(&mut self) {
        if self.busy {
            return;
        }
        if is_demo() {
            let nics = demo_nics();
            self.on_loaded(Ok((true, nics)));
            return;
        }
        self.busy = true;
        self.spawn(|| Msg::Loaded(run_query()));
    }

    fn on_loaded(&mut self, res: Result<(bool, Vec<Nic>), String>) {
        self.busy = false;
        self.has_backup = if is_demo() {
            false
        } else {
            backup_path().exists()
        };
        match res {
            Ok((elevated, nics)) => {
                self.elevated = elevated;
                self.nics = nics;
                self.changed = false;
                self.got_data = true;
            }
            Err(e) => {
                self.got_data = true;
                self.nics.clear();
                self.msg = Some((Tone::Err, format!("读取网卡失败：{e}")));
            }
        }
    }

    fn start_apply(&mut self) {
        if self.busy || self.nics.is_empty() {
            return;
        }
        self.msg = None;
        let nics = self.nics.clone();
        if is_demo() {
            for (i, nic) in self.nics.iter_mut().enumerate() {
                nic.metric = 10 * (i as i64 + 1);
                nic.auto = false;
            }
            self.changed = false;
            self.msg = Some((
                Tone::Ok,
                "已应用（演示）：按当前顺序写入跃点数 10、20、30…".into(),
            ));
            return;
        }
        self.busy = true;
        self.spawn(move || {
            let res = (|| {
                write_backup(&nics)?;
                run_ps(&apply_script(&nics))?;
                Ok(())
            })();
            Msg::Applied(res)
        });
    }

    fn start_restore(&mut self) {
        if self.busy {
            return;
        }
        self.msg = None;
        if is_demo() {
            self.nics = demo_nics();
            self.changed = false;
            self.msg = Some((Tone::Ok, "已恢复为原来的跃点设置（演示）".into()));
            return;
        }
        self.busy = true;
        let path = backup_path();
        self.spawn(move || {
            let res = (|| {
                let text =
                    std::fs::read_to_string(&path).map_err(|e| format!("读取备份失败：{e}"))?;
                let script = restore_script(&text)?;
                run_ps(&script)?;
                let _ = std::fs::remove_file(&path);
                Ok(())
            })();
            Msg::Restored(res)
        });
    }
}

impl App for State {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        draw(self, ui);
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        if !app.windows().is_empty() {
            self.seen_window = true;
        } else if self.seen_window {
            app.quit();
            return;
        }
        self.waker = Some(app.waker());
        if let Some(instance) = &self.instance {
            instance.wake_with(app.waker());
            for activation in instance.activations() {
                let _ = activation.args();
                app.focus_window(Window::MAIN);
            }
        }
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Loaded(res) => self.on_loaded(res),
                Msg::Applied(res) => {
                    self.busy = false;
                    match res {
                        Ok(()) => {
                            self.changed = false;
                            self.msg = Some((
                                Tone::Ok,
                                "已应用：按当前顺序写入接口跃点数 10、20、30…".into(),
                            ));
                            self.start_load();
                        }
                        Err(e) => self.msg = Some((Tone::Err, format!("应用失败：{e}"))),
                    }
                }
                Msg::Restored(res) => {
                    self.busy = false;
                    match res {
                        Ok(()) => {
                            self.msg = Some((Tone::Ok, "已恢复为原来的跃点设置".into()));
                            self.start_load();
                        }
                        Err(e) => self.msg = Some((Tone::Err, format!("恢复失败：{e}"))),
                    }
                }
            }
        }
        if !self.started {
            self.started = true;
            self.start_load();
        }
    }
}

fn draw(s: &mut State, ui: &mut Ui<'_>) {
    let t = ui.theme();
    let mut action: Option<Action> = None;

    ui.column().w_fill().h_fill().p(20).gap(12).children(|ui| {
        ui.row().w_fill().items_center().justify_between().children(|ui| {
            ui.column().gap(4).children(|ui| {
                ui.heading("网卡优先级");
                ui.text("列表越靠上优先级越高；应用后按顺序写入 Windows 接口跃点数 10、20、30…")
                    .text_sm()
                    .muted();
            });
            if s.busy {
                ui.spinner().size(18);
            }
        });

        ui.row().w_fill().gap(8).items_center().children(|ui| {
            if ui
                .button("刷新")
                .icon(IconName::Refresh)
                .disabled(s.busy)
                .clicked()
            {
                action = Some(Action::Refresh);
            }
            if ui
                .button("恢复原设置")
                .icon(IconName::RotateCcw)
                .disabled(s.busy || !s.has_backup)
                .tooltip("把网卡跃点恢复为首次应用前保存的原始设置")
                .clicked()
            {
                action = Some(Action::Restore);
            }
            ui.spacer();
            if ui
                .button("应用优先级")
                .icon(IconName::Check)
                .primary()
                .disabled(s.busy || s.nics.is_empty())
                .clicked()
            {
                action = Some(Action::Apply);
            }
        });

        if s.changed && !s.busy {
            ui.row().w_fill().px(2).items_center().gap(6).children(|ui| {
                ui.icon(IconName::Info);
                ui.text("网卡顺序已修改，点击「应用优先级」后生效。").text_sm().muted();
            });
        }
        if !s.elevated && s.got_data && !s.demo {
            ui.alert("当前不是管理员权限，修改跃点数可能失败。请关闭后右键选择「以管理员身份运行」。")
                .title("权限不足")
                .warning();
        }
        if let Some((tone, text)) = &s.msg {
            match tone {
                Tone::Ok => {
                    ui.alert(text).success();
                }
                Tone::Err => {
                    ui.alert(text).danger();
                }
            }
        }

        if s.nics.is_empty() && s.got_data {
            ui.empty("未找到可调整的网卡")
                .description("请确认系统中有已安装的物理或虚拟网卡，然后点击「刷新」。");
        } else if !s.got_data && s.busy {
            ui.text("正在读取网卡信息…").muted();
        } else {
            let mut clicked: Option<Action> = None;
            ui.scroll().w_fill().h_fill().gap(8).children(|ui| {
                for (i, nic) in s.nics.iter().enumerate() {
                    draw_row(ui, &t, s.busy, s.nics.len(), i, nic, &mut clicked);
                }
            });
            if clicked.is_some() {
                action = clicked;
            }
        }
    });

    match action {
        Some(Action::Up(i)) if i > 0 => {
            s.nics.swap(i, i - 1);
            s.changed = true;
        }
        Some(Action::Down(i)) if i + 1 < s.nics.len() => {
            s.nics.swap(i, i + 1);
            s.changed = true;
        }
        Some(Action::Refresh) => {
            s.msg = None;
            s.start_load();
        }
        Some(Action::Apply) => s.start_apply(),
        Some(Action::Restore) => s.start_restore(),
        _ => {}
    }
}

fn draw_row(
    ui: &mut Ui<'_>,
    t: &Theme,
    busy: bool,
    total: usize,
    i: usize,
    nic: &Nic,
    action: &mut Option<Action>,
) {
    let up = nic.status.eq_ignore_ascii_case("up");
    let ip = if nic.ip.is_empty() { "—" } else { nic.ip.as_str() };
    let metric = if nic.auto {
        format!("自动 {}", nic.metric)
    } else {
        format!("手动 {}", nic.metric)
    };
    let highlight = i == 0 && !busy;
    let border = if highlight { t.accent } else { t.border };

    ui.row()
        .w_fill()
        .px(14)
        .py(10)
        .gap(12)
        .items_center()
        .bg(t.surface)
        .rounded(8)
        .border(1, border)
        .children(|ui| {
            ui.text(format_args!("{}", i + 1))
                .w(24)
                .font_semibold()
                .text_align(Align::Center)
                .muted();
            ui.column().w_fill().gap(3).children(|ui| {
                ui.row().gap(8).items_center().children(|ui| {
                    ui.text(&nic.name).font_semibold();
                    if i == 0 {
                        ui.badge("最高").primary();
                    }
                });
                let desc = if nic.desc.is_empty() { "—" } else { nic.desc.as_str() };
                ui.text(desc).text_sm().muted().truncate();
            });
            ui.text(if up { "已连接" } else { "未连接" })
                .w(54)
                .text_sm()
                .text_color(if up { t.success } else { t.muted_foreground });
            ui.text(ip).w(112).text_sm().mono();
            ui.text(metric)
                .w(80)
                .text_sm()
                .muted()
                .tabular_nums(true)
                .text_align(Align::End);
            if ui
                .button("")
                .icon(IconName::ChevronUp)
                .icon_only()
                .small()
                .disabled(busy || i == 0)
                .tooltip("上移")
                .clicked()
            {
                *action = Some(Action::Up(i));
            }
            if ui
                .button("")
                .icon(IconName::ChevronDown)
                .icon_only()
                .small()
                .disabled(busy || i + 1 >= total)
                .tooltip("下移")
                .clicked()
            {
                *action = Some(Action::Down(i));
            }
        });
}

fn app_icon() -> Bitmap {
    let n = 32usize;
    let mut px = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let r = 7.0f32;
            let cx = fx.clamp(r, 32.0 - r);
            let cy = fy.clamp(r, 32.0 - r);
            if (fx - cx).powi(2) + (fy - cy).powi(2) > r * r {
                continue;
            }
            let mut c = [37u8, 99, 235, 255];
            let up_shaft = fx >= 9.0 && fx <= 12.0 && fy >= 13.0 && fy <= 25.0;
            let up_head = fy >= 6.0 && fy <= 13.0 && (fx - 10.5).abs() <= (fy - 6.0) * 0.75;
            let down_shaft = fx >= 20.0 && fx <= 23.0 && fy >= 7.0 && fy <= 19.0;
            let down_head = fy >= 19.0 && fy <= 26.0 && (fx - 21.5).abs() <= (26.0 - fy) * 0.75;
            if up_shaft || up_head || down_shaft || down_head {
                c = [255, 255, 255, 255];
            }
            let o = (y * n + x) * 4;
            px[o..o + 4].copy_from_slice(&c);
        }
    }
    Bitmap::from_rgba(n as u32, n as u32, px).expect("32x32 bitmap")
}

fn main() -> Result<(), cpui::Error> {
    let instance = match SingleInstance::acquire(APP_ID) {
        Ok(Acquired::Held(instance)) => Some(instance),
        Ok(Acquired::Forwarded) => return Ok(()),
        Err(error) => {
            eprintln!("single instance unavailable: {error}");
            None
        }
    };
    let (tx, rx) = mpsc::channel();
    let state = State {
        instance,
        seen_window: false,
        nics: Vec::new(),
        elevated: false,
        started: false,
        busy: false,
        changed: false,
        has_backup: false,
        demo: is_demo(),
        got_data: false,
        msg: None,
        tx,
        rx,
        waker: None,
    };
    let options = Options::new("网卡优先级")
        .app_id(APP_ID)
        .size(880, 620)
        .min_size(720, 440)
        .icon(app_icon())
        .theme(Theme::light().with_accent(Color::hex(0x2563EB)));
    cpui::run(options, state)
}
