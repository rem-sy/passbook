use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, FilePath};
use futures_util::StreamExt;

/// 应用数据根目录（setup 时确定，供命令读取）
struct DataRoot(PathBuf);

/// 默认数据库文件位置：<数据根目录>/passwords.db
fn default_db_path(app: &AppHandle) -> PathBuf {
    match app.try_state::<DataRoot>() {
        Some(root) => root.0.join("passwords.db"),
        None => PathBuf::from("passwords.db"),
    }
}

/// 前端获取默认数据库路径（设置界面展示用）
#[tauri::command]
fn get_default_db_path(app: AppHandle) -> String {
    default_db_path(&app).to_string_lossy().to_string()
}

/// 读取数据库文件字节（文件不存在返回 null）
#[tauri::command]
fn read_db_file(path: String) -> Result<Option<Vec<u8>>, String> {
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Ok(None);
    }
    fs::read(&p).map(Some).map_err(|e| e.to_string())
}

/// 原子写入数据库文件：先写临时文件再改名，避免写入中断损坏数据
#[tauri::command]
fn write_db_file(path: String, bytes: Vec<u8>) -> Result<(), String> {
    write_db_bytes(&path, &bytes)
}

/// v4.1.1：base64 写库——JSON 数字数组 IPC 随库体积线性变慢（兆级库删除近 10 秒），base64 一次编解码即可
#[tauri::command]
fn write_db_file_b64(path: String, b64: String) -> Result<(), String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| format!("base64 解码失败: {e}"))?;
    write_db_bytes(&path, &bytes)
}

fn write_db_bytes(p_str: &str, bytes: &[u8]) -> Result<(), String> {
    let p = PathBuf::from(p_str);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = p.with_extension("tmp");
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &p).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })
}

/// v4.1.1：base64 读库（同理避免 JSON 数字数组大载荷）
#[tauri::command]
fn read_db_file_b64(path: String) -> Result<Option<String>, String> {
    use base64::Engine as _;
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Ok(None);
    }
    let bytes = fs::read(&p).map_err(|e| e.to_string())?;
    Ok(Some(
        base64::engine::general_purpose::STANDARD.encode(&bytes),
    ))
}

/// v4.3.0：读取并清空随手记 pending 队列文件（手机快捷方式/分享写入的 JSON 行）。
/// 返回 base64 编码的文件内容（IPC 走 b64 惯例）；读完即清空（消费语义）。
/// 路径双候选：数据根目录与 files/ 子目录（QuickNoteActivity 按 dataDir 根写入）。
#[tauri::command]
fn read_pending_notes(app: AppHandle) -> Result<Option<String>, String> {
    use base64::Engine as _;
    let root = match app.try_state::<DataRoot>() {
        Some(r) => r.0.clone(),
        None => return Ok(None),
    };
    for cand in [
        root.join("pending_quicknotes.jsonl"),
        root.join("files").join("pending_quicknotes.jsonl"),
    ] {
        if cand.exists() {
            let bytes = fs::read(&cand).map_err(|e| e.to_string())?;
            // 清空队列（写入空文件而非删除，避免与原生追加方竞争重建）
            fs::write(&cand, b"").map_err(|e| e.to_string())?;
            if bytes.is_empty() {
                continue;
            }
            return Ok(Some(base64::engine::general_purpose::STANDARD.encode(&bytes)));
        }
    }
    Ok(None)
}

/// v4.4.0：读取并清空文件仓 pending 队列（ShareFileActivity/OpenFileActivity 写入的 JSON 行）。
/// 返回 base64 内容；读完清空（消费语义），路径双候选同 read_pending_notes 惯例。
#[tauri::command]
fn read_pending_files(app: AppHandle) -> Result<Option<String>, String> {
    use base64::Engine as _;
    let root = match app.try_state::<DataRoot>() {
        Some(r) => r.0.clone(),
        None => return Ok(None),
    };
    for cand in [
        root.join("pending_files.jsonl"),
        root.join("files").join("pending_files.jsonl"),
    ] {
        if cand.exists() {
            let bytes = fs::read(&cand).map_err(|e| e.to_string())?;
            fs::write(&cand, b"").map_err(|e| e.to_string())?;
            if bytes.is_empty() {
                continue;
            }
            return Ok(Some(base64::engine::general_purpose::STANDARD.encode(&bytes)));
        }
    }
    Ok(None)
}

/// v4.10.0：已注册全局快捷键登记表（key → Shortcut），各快捷键独立注销互不影响。
/// v4.3.0 原实现 unregister_all 会把快捷面板的 Alt+P 一并杀掉，已废弃该写法。
#[cfg(windows)]
struct RegisteredShortcuts(std::sync::Mutex<std::collections::HashMap<String, tauri_plugin_global_shortcut::Shortcut>>);

/// v4.10.0：关闭主窗行为——true=最小化到托盘，false=直接退出（设置页可改，前端启动时同步）。
struct CloseToTray(AtomicBool);

/// 注册/更换一个全局快捷键（只注销同名旧键，不影响其他快捷键）。
#[cfg(windows)]
fn register_named_shortcut<F>(app: &AppHandle, name: &str, accel: &str, handler: F) -> Result<(), String>
where
    F: Fn(&AppHandle) + Send + Sync + 'static,
{
    use tauri_plugin_global_shortcut::GlobalShortcutExt;

    let gs = app.global_shortcut();
    let shortcut: tauri_plugin_global_shortcut::Shortcut =
        accel.parse().map_err(|e| format!("快捷键格式无效: {e:?}"))?;
    // 先换登记表，拿回旧键精确注销（不存在则无操作）
    let old = {
        let state = app.state::<RegisteredShortcuts>();
        let mut map = state.0.lock().map_err(|e| e.to_string())?;
        map.insert(name.to_string(), shortcut.clone())
    };
    if let Some(prev) = old {
        let _ = gs.unregister(prev);
    }
    let app2 = app.clone();
    gs.on_shortcut(shortcut, move |_app, _s, event| {
        if event.state() == tauri_plugin_global_shortcut::ShortcutState::Pressed {
            handler(&app2);
        }
    })
    .map_err(|e| format!("注册全局快捷键失败: {e}"))?;
    Ok(())
}

/// v4.3.0：注册/更换桌面随手记全局快捷键（默认 Ctrl+Alt+N，设置里可改）。
/// 触发时读剪贴板 → 弹主窗 → 事件 quicknote-clip（payload=base64 文本）交前端确认入库。
#[cfg(windows)]
#[tauri::command]
fn set_quicknote_shortcut(app: AppHandle, accel: String) -> Result<(), String> {
    use base64::Engine as _;
    use tauri_plugin_clipboard_manager::ClipboardExt;

    register_named_shortcut(&app, "quicknote", &accel, move |app| {
        let text = app.clipboard().read_text().ok().unwrap_or_default();
        if !text.trim().is_empty() {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
            let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
            let _ = app.emit("quicknote-clip", b64);
        }
    })
}

#[cfg(not(windows))]
#[tauri::command]
fn set_quicknote_shortcut(_app: AppHandle, _accel: String) -> Result<(), String> {
    Ok(()) // 桌面（Windows）专属；移动端无全局快捷键概念
}

/// v4.10.0：注册/更换快捷面板全局快捷键（默认 Alt+P）。触发即切换快捷面板小窗显隐。
#[cfg(windows)]
#[tauri::command]
fn set_quickpanel_shortcut(app: AppHandle, accel: String) -> Result<(), String> {
    register_named_shortcut(&app, "quickpanel", &accel, |app| {
        quick_panel_toggle(app);
    })
}

#[cfg(not(windows))]
#[tauri::command]
fn set_quickpanel_shortcut(_app: AppHandle, _accel: String) -> Result<(), String> {
    Ok(()) // 桌面（Windows）专属；移动端无全局快捷键概念
}

/// v4.10.0：切换快捷面板小窗（Alt+P / 托盘菜单共用入口）。
/// 已存在则切换显隐；不存在则创建（无边框、置顶、不进任务栏、可缩放，位于鼠标附近）。
/// v4.12.0：尺寸/位置记忆（数据根目录 quick-window.json），创建时恢复上次尺寸。
#[cfg(desktop)]
fn quick_panel_toggle(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("quick") {
        match w.is_visible() {
            Ok(true) => quick_panel_hide(app.clone()),
            _ => quick_panel_show(app, &w),
        }
        return;
    }
    let wv_dir = app
        .try_state::<DataRoot>()
        .map(|r| r.0.join("webview2"))
        .unwrap_or_else(|| PathBuf::from("webview2"));
    let _ = fs::create_dir_all(&wv_dir);
    let pref = quick_pref_size(app);
    let mut wb = tauri::WebviewWindowBuilder::new(
        app,
        "quick",
        tauri::WebviewUrl::App("quick.html".into()),
    )
    .title("快捷面板")
    .inner_size(pref.0, pref.1)
    .resizable(true)
    .decorations(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .min_inner_size(360.0, 420.0)
    .visible(false)
    .data_directory(wv_dir); // 与主窗同 profile：共享 localStorage（设置/生成器偏好/PIN 哈希）
    #[cfg(windows)]
    {
        // v4.12.0：右下角自定义缩放手柄语义（阴影由 CSS 画，这里只保留原生边框以支持拖拽缩放）
        wb = wb.shadow(true);
    }
    match wb.build()
    {
        Ok(w) => quick_panel_show(app, &w),
        Err(e) => eprintln!("[passbook] quick panel build error: {e}"),
    }
}

/// v4.12.0：快捷面板尺寸记忆文件路径（<数据根>/quick-window.json）
#[cfg(desktop)]
fn quick_pref_path(app: &AppHandle) -> PathBuf {
    app.try_state::<DataRoot>()
        .map(|r| r.0.join("quick-window.json"))
        .unwrap_or_else(|| PathBuf::from("quick-window.json"))
}

/// 读取记忆尺寸（缺失/损坏时回退默认 430x560；下限 360x420）
#[cfg(desktop)]
fn quick_pref_size(app: &AppHandle) -> (f64, f64) {
    if let Ok(text) = fs::read_to_string(quick_pref_path(app)) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            let w = v.get("w").and_then(|x| x.as_f64()).unwrap_or(430.0).clamp(360.0, 1600.0);
            let h = v.get("h").and_then(|x| x.as_f64()).unwrap_or(560.0).clamp(420.0, 1200.0);
            return (w, h);
        }
    }
    (430.0, 560.0)
}

/// 显示并定位快捷面板：优先放在鼠标所在位置附近，回退主显示器居中偏上。
#[cfg(desktop)]
fn quick_panel_show(app: &AppHandle, w: &tauri::WebviewWindow) {
    let size = w.outer_size().unwrap_or_default();
    let (ww, wh) = (size.width as i32, size.height as i32);
    let mut pos: Option<(i32, i32)> = None;
    if let Ok(cursor) = app.cursor_position() {
        let (cx, cy) = (cursor.x as i32, cursor.y as i32);
        let monitor = app
            .monitor_from_point(cursor.x, cursor.y)
            .or_else(|_| app.primary_monitor())
            .ok()
            .flatten();
        if let Some(m) = monitor {
            let msz = m.size();
            let mpos = m.position();
            // 目标：鼠标右下方偏移 8px；越出工作区则向左/上翻折；再兜底夹紧到显示器内
            let mut x = cx + 8;
            let mut y = cy + 8;
            let max_x = mpos.x + msz.width as i32 - ww;
            let max_y = mpos.y + msz.height as i32 - wh;
            if x > max_x { x = cx - ww - 8; }
            if y > max_y { y = cy - wh - 8; }
            x = x.clamp(mpos.x, max_x.max(mpos.x));
            y = y.clamp(mpos.y, max_y.max(mpos.y));
            pos = Some((x, y));
        }
    }
    if let Some((x, y)) = pos {
        let _ = w.set_position(tauri::PhysicalPosition::new(x, y));
    } else if let Ok(Some(m)) = app.primary_monitor() {
        let msz = m.size();
        let mpos = m.position();
        let x = mpos.x + (msz.width as i32 - ww) / 2;
        let y = mpos.y + (msz.height as i32 - wh) / 3;
        let _ = w.set_position(tauri::PhysicalPosition::new(x, y));
    }
    let _ = w.show();
    let _ = w.set_focus();
}

#[cfg(not(desktop))]
fn quick_panel_toggle(_app: &AppHandle) {}

/// 隐藏快捷面板，通知主窗重新检查后台锁。
#[tauri::command]
fn quick_panel_hide(app: AppHandle) {
    if let Some(w) = app.get_webview_window("quick") {
        if matches!(w.is_visible(), Ok(true)) && w.hide().is_ok() {
            let _ = app.emit_to("main", "vault-window-hidden", ());
        }
    }
}

/// v4.12.0：应用快捷面板尺寸（前端右下角自定义缩放手柄的 pointermove 里逐帧调用；
/// 系统原生 start_resize_dragging 在 WebviewWindow 上未公开，故走前端自定义 resize + Rust set_size）。
#[cfg(desktop)]
#[tauri::command]
async fn quick_panel_apply_size(app: AppHandle, w: f64, h: f64) -> Result<(), String> {
    let w = w.clamp(360.0, 1600.0);
    let h = h.clamp(420.0, 1200.0);
    if let Some(win) = app.get_webview_window("quick") {
        win.set_size(tauri::LogicalSize::new(w, h)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(not(desktop))]
#[tauri::command]
async fn quick_panel_apply_size(_app: AppHandle, _w: f64, _h: f64) -> Result<(), String> {
    Ok(())
}

/// v4.12.0：保存快捷面板记忆尺寸（前端 resize 手柄松手时调用；写 <数据根>/quick-window.json）
#[cfg(desktop)]
#[tauri::command]
async fn quick_panel_save_size(app: AppHandle, w: f64, h: f64) -> Result<(), String> {
    let w = w.clamp(360.0, 1600.0);
    let h = h.clamp(420.0, 1200.0);
    let path = quick_pref_path(&app);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    fs::write(&path, serde_json::json!({ "w": w, "h": h }).to_string())
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(not(desktop))]
#[tauri::command]
async fn quick_panel_save_size(_app: AppHandle, _w: f64, _h: f64) -> Result<(), String> {
    Ok(())
}

/// v4.10.0：从快捷面板打开主界面（PIN 门/未就绪提示的「打开主界面」按钮）。
#[tauri::command]
fn quick_panel_open_main(app: AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        // unminimize 为桌面专属 API（移动端无最小化概念，Android 编译不通过）
        #[cfg(desktop)]
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
    quick_panel_hide(app);
}

/// v4.11.4：复制 PNG 图片到系统剪贴板（桌面 Windows）。
/// WebView 的 navigator.clipboard.write(ClipboardItem) 在 Tauri 下不稳：CSP connect-src 拦截
/// data: fetch、await 后丢 transient user activation——改走 Win32 剪贴板，PNG 原始格式 + CF_DIB 双写
/// （PNG 格式供聊天软件/浏览器识别，DIB 供画图等传统软件识别）。
#[cfg(windows)]
#[tauri::command]
fn clipboard_write_png(png_b64: String) -> Result<(), String> {
    use base64::Engine as _;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatA, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_DIB;
    use windows::core::s;

    fn put(fmt: u32, bytes: &[u8]) -> Result<(), String> {
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).map_err(|e| e.to_string())?;
            let dst = GlobalLock(h);
            if dst.is_null() {
                return Err("GlobalLock 失败".into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, bytes.len());
            let _ = GlobalUnlock(h);
            let handle = windows::Win32::Foundation::HANDLE(h.0);
            SetClipboardData(fmt, Some(handle)).map_err(|e| e.to_string())?;
            Ok(())
        }
    }

    let png = base64::engine::general_purpose::STANDARD
        .decode(png_b64.trim())
        .map_err(|e| format!("base64 解码失败: {e}"))?;
    let img = image::load_from_memory(&png)
        .map_err(|e| format!("PNG 解码失败: {e}"))?
        .to_rgba8();
    let (w, h) = img.dimensions();

    // CF_DIB：BITMAPINFOHEADER(40B) + BGRA 像素（biHeight 取负 = top-down，免翻转）
    let mut dib: Vec<u8> = Vec::with_capacity(40 + (w * h * 4) as usize);
    dib.extend_from_slice(&40u32.to_le_bytes());            // biSize
    dib.extend_from_slice(&(w as i32).to_le_bytes());       // biWidth
    dib.extend_from_slice(&(-(h as i32)).to_le_bytes());    // biHeight（负 = top-down）
    dib.extend_from_slice(&1u16.to_le_bytes());             // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes());            // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes());             // biCompression = BI_RGB
    dib.extend_from_slice(&((w * h * 4) as u32).to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&[0u8; 16]);                      // 分辨率/颜色表全 0
    for p in img.pixels() {
        dib.extend_from_slice(&[p[2], p[1], p[0], p[3]]);   // RGBA → BGRA
    }

    unsafe {
        if !OpenClipboard(None).is_ok() {
            return Err("无法打开剪贴板（被其他程序占用）".into());
        }
        let result = (|| -> Result<(), String> {
            EmptyClipboard().map_err(|e| e.to_string())?;
            put(CF_DIB.0 as u32, &dib)?;
            let png_fmt = RegisterClipboardFormatA(s!("PNG"));
            if png_fmt != 0 {
                let _ = put(png_fmt, &png); // 失败不致命（DIB 已写入）
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
#[tauri::command]
fn clipboard_write_png(_png_b64: String) -> Result<(), String> {
    Err("此平台不支持复制图片到剪贴板".into())
}

/// v4.10.0：设置「关闭主窗 = 最小化到托盘」开关（前端启动/保存设置时同步，默认开）。
#[tauri::command]
fn set_tray_mode(app: AppHandle, enabled: bool) {
    if let Some(t) = app.try_state::<CloseToTray>() {
        t.0.store(enabled, Ordering::Relaxed);
    }
}

/* ---------- v4.11.0：开机自启动（桌面） ---------- */

/// 查询开机自启动当前状态（注册表/启动项实际值，不依赖本地存储）。
#[cfg(desktop)]
#[tauri::command]
fn get_autostart(app: AppHandle) -> Result<bool, String> {
    use tauri_plugin_autostart::ManagerExt;
    app.autolaunch().is_enabled().map_err(|e| e.to_string())
}

#[cfg(not(desktop))]
#[tauri::command]
fn get_autostart(_app: AppHandle) -> Result<bool, String> {
    Ok(false) // 桌面专属；移动端无此概念
}

/// 设置/取消开机自启动（Windows 写当前用户注册表 Run 项，免管理员）。
#[cfg(desktop)]
#[tauri::command]
fn set_autostart(app: AppHandle, enabled: bool) -> Result<bool, String> {
    use tauri_plugin_autostart::ManagerExt;
    let al = app.autolaunch();
    if enabled {
        al.enable().map_err(|e| format!("启用开机自启动失败: {e}"))?;
    } else {
        al.disable().map_err(|e| format!("取消开机自启动失败: {e}"))?;
    }
    al.is_enabled().map_err(|e| e.to_string())
}

#[cfg(not(desktop))]
#[tauri::command]
fn set_autostart(_app: AppHandle, _enabled: bool) -> Result<bool, String> {
    Ok(false) // 桌面专属；移动端无此概念
}

/// 备份快照文件元信息（v2.2.0 自动备份）
#[derive(serde::Serialize)]
struct BackupFileInfo {
    name: String,
    size: u64,
    mtime_ms: i64,
}

/// 备份快照目录：<数据根目录>/backups
#[tauri::command]
fn get_backups_dir(app: AppHandle) -> String {
    let dir = match app.try_state::<DataRoot>() {
        Some(root) => root.0.join("backups"),
        None => PathBuf::from("backups"),
    };
    let _ = fs::create_dir_all(&dir);
    dir.to_string_lossy().to_string()
}

/// 列出目录内指定后缀的文件（按修改时间降序由前端排序，此处保持任意序）
#[tauri::command]
fn list_dir_files(dir: String, ext: String) -> Result<Vec<BackupFileInfo>, String> {
    let p = PathBuf::from(&dir);
    if !p.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&p).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let matches_ext = if ext.is_empty() {
            true
        } else {
            path.extension().map(|e| e.to_string_lossy().eq_ignore_ascii_case(&ext)).unwrap_or(false)
        };
        if !matches_ext {
            continue;
        }
        let meta = entry.metadata().map_err(|e| e.to_string())?;
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        out.push(BackupFileInfo { name, size: meta.len(), mtime_ms });
    }
    Ok(out)
}

/// 删除文件（用于备份滚动清理；不存在视为成功）
#[tauri::command]
fn delete_file(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Ok(());
    }
    fs::remove_file(&p).map_err(|e| e.to_string())
}

/* ---------------- 文件仓（v4.4.0）：加密本体分桶存文件系统，绝不进 SQLite ---------------- */

/// 文件仓存储根目录：<数据根>/files-store；桶内相对路径 <sha256前两位>/<sha256> 由前端 PassFiles.bucketPath 计算
fn files_store_dir(app: &AppHandle) -> PathBuf {
    match app.try_state::<DataRoot>() {
        Some(root) => root.0.join("files-store"),
        None => PathBuf::from("files-store"),
    }
}

/// 前端获取文件仓目录（展示用）
#[tauri::command]
fn get_files_store_dir(app: AppHandle) -> String {
    files_store_dir(&app).to_string_lossy().to_string()
}

/// 写入加密本体（字节 IPC 一律 b64）：sha256 定位桶路径，原子写（先 tmp 再改名）
#[tauri::command]
fn store_blob_write_b64(app: AppHandle, sha256: String, b64: String) -> Result<(), String> {
    use base64::Engine as _;
    let s = sha256.trim().to_lowercase();
    if s.len() != 64 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("sha256 格式非法".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| format!("base64 解码失败: {e}"))?;
    let rel = PathBuf::from(&s[..2]).join(&s);
    let p = files_store_dir(&app).join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = p.with_extension("tmp");
    fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &p).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })
}

/// 读取加密本体（b64）；不存在返回 null
#[tauri::command]
fn store_blob_read_b64(app: AppHandle, sha256: String) -> Result<Option<String>, String> {
    use base64::Engine as _;
    let s = sha256.trim().to_lowercase();
    let p = files_store_dir(&app).join(PathBuf::from(&s[..2]).join(&s));
    if !p.exists() {
        return Ok(None);
    }
    let bytes = fs::read(&p).map_err(|e| e.to_string())?;
    Ok(Some(base64::engine::general_purpose::STANDARD.encode(&bytes)))
}

/// 本体是否已存在（sha256 去重：已存在则跳过重写）
#[tauri::command]
fn store_blob_exists(app: AppHandle, sha256: String) -> Result<bool, String> {
    let s = sha256.trim().to_lowercase();
    let p = files_store_dir(&app).join(PathBuf::from(&s[..2]).join(&s));
    Ok(p.exists())
}

/// 物理删除本体（引用计数归零后调用）；返回是否确实删除
#[tauri::command]
fn store_blob_delete(app: AppHandle, sha256: String) -> Result<bool, String> {
    let s = sha256.trim().to_lowercase();
    let p = files_store_dir(&app).join(PathBuf::from(&s[..2]).join(&s));
    if p.exists() {
        fs::remove_file(&p).map_err(|e| e.to_string())?;
        // 桶目录空了顺手清掉（忽略失败）
        if let Some(dir) = p.parent() {
            let _ = fs::remove_dir(dir);
        }
        Ok(true)
    } else {
        Ok(false)
    }
}

/// 列出全部本体 sha256（换密钥重加密 / 一致性校验用）
#[tauri::command]
fn store_blob_list(app: AppHandle) -> Result<Vec<String>, String> {
    let root = files_store_dir(&app);
    let mut out = Vec::new();
    if let Ok(dirs) = fs::read_dir(&root) {
        for d in dirs.flatten() {
            if let Ok(files) = fs::read_dir(d.path()) {
                for f in files.flatten() {
                    if let Some(name) = f.file_name().to_str() {
                        if name.len() == 64 && name.chars().all(|c| c.is_ascii_hexdigit()) {
                            out.push(name.to_lowercase());
                        }
                    }
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

/// v4.4.0：多选文件（桌面导入通道，pick_import_db 的泛化多选版，旧命令语义不变）。
/// 返回 [{ name, path, size }]；字节由前端按需 read_file_bytes_b64 逐个读取（b64 IPC）。
#[derive(serde::Serialize)]
struct PickedFile {
    name: String,
    path: String,
    size: u64,
}

#[tauri::command]
async fn pick_files(app: AppHandle) -> Result<Option<Vec<PickedFile>>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("选择要导入文件仓的文件")
        .pick_files(move |fs| {
            let _ = tx.send(fs.and_then(|list| {
                let mut out = Vec::new();
                for fp in list {
                    if let FilePath::Path(p) = fp {
                        out.push(p);
                    }
                }
                if out.is_empty() { None } else { Some(out) }
            }));
        });
    let picked = rx.await.unwrap_or(None);
    match picked {
        None => Ok(None),
        Some(paths) => {
            let mut out = Vec::new();
            for p in paths {
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                out.push(PickedFile { name, path: p.to_string_lossy().to_string(), size });
            }
            Ok(Some(out))
        }
    }
}

/// 读取任意本地文件字节（b64；桌面 pick_files 选中后由前端逐个拉取）
#[tauri::command]
fn read_file_bytes_b64(path: String) -> Result<Option<String>, String> {
    use base64::Engine as _;
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Ok(None);
    }
    let bytes = fs::read(&p).map_err(|e| e.to_string())?;
    Ok(Some(base64::engine::general_purpose::STANDARD.encode(&bytes)))
}

/// 解密后预览/系统打开临时文件：<cache>/filehub_tmp/<name>（FileProvider file_paths 覆盖 cache-path filehub_tmp/）
#[tauri::command]
fn filehub_temp_write_b64(app: AppHandle, name: String, b64: String) -> Result<String, String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| format!("base64 解码失败: {e}"))?;
    let dir = app.path().cache_dir().map_err(|e| e.to_string())?.join("filehub_tmp");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // 文件名去路径分隔符，防逃逸
    let safe = name.replace(['/', '\\'], "_");
    let p = dir.join(safe);
    fs::write(&p, &bytes).map_err(|e| e.to_string())?;
    Ok(p.to_string_lossy().to_string())
}

/// 桌面「用系统应用打开」：shell open（Android 走 __passbook_saf.open 原生桥，不经此命令）
#[tauri::command]
#[cfg(windows)]
fn shell_open(path: String) -> Result<(), String> {
    std::process::Command::new("cmd")
        .args(["/c", "start", "", &path])
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// 非 Windows 平台占位（Android 走 __passbook_saf.open 原生桥，不经此命令）
#[tauri::command]
#[cfg(not(windows))]
fn shell_open(_path: String) -> Result<(), String> {
    Err("此平台不支持系统打开".into())
}

/// v4.4.0：文件仓导出 zip（加密本体 + 清单）——export_bytes 的 b64 版（大数据 IPC 惯例）
#[tauri::command]
async fn export_bytes_b64(app: AppHandle, b64: String, suggested_name: String) -> Result<Option<String>, String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| format!("base64 解码失败: {e}"))?;
    export_bytes(app, bytes, suggested_name).await
}

/// 附件等二进制另存为（v2.4.0）：弹保存对话框写文件
#[tauri::command]
async fn export_bytes(app: AppHandle, bytes: Vec<u8>, suggested_name: String) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("保存附件")
        .set_file_name(&suggested_name)
        .save_file(move |f| {
            let _ = tx.send(f.and_then(|fp| match fp {
                FilePath::Path(p) => Some(p),
                _ => None,
            }));
        });
    let dest = rx.await.unwrap_or(None);
    if let Some(dest) = dest {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&dest, &bytes).map_err(|e| e.to_string())?;
        Ok(Some(dest.to_string_lossy().to_string()))
    } else {
        Ok(None)
    }
}

/// 弹出保存对话框，让用户选择数据库文件的新位置
#[tauri::command]
async fn pick_db_path(app: AppHandle) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("选择数据库文件位置")
        .set_file_name("passwords.db")
        .add_filter("SQLite 数据库", &["db"])
        .save_file(move |f| {
            let _ = tx.send(f.and_then(|fp| match fp {
                FilePath::Path(p) => Some(p.to_string_lossy().to_string()),
                _ => None,
            }));
        });
    Ok(rx.await.unwrap_or(None))
}

/// v3.0.9：Android WebView 外部请求（fetch/img）全被 tauri 拦截层拦截，
/// favicon 改由 reqwest 下载并转 data:URL 注入。限 512KB、超时 8s；
/// content-type image/* 或图片魔数（PNG/GIF/JPEG/ICO）才返回 Some，否则 None。
#[tauri::command]
async fn favicon_fetch(url: String) -> Result<Option<String>, String> {
    fn b64_std(data: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
        for c in data.chunks(3) {
            let b0 = c[0] as u32;
            let b1 = *c.get(1).unwrap_or(&0) as u32;
            let b2 = *c.get(2).unwrap_or(&0) as u32;
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(T[(n >> 18) as usize & 63] as char);
            out.push(T[(n >> 12) as usize & 63] as char);
            out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
            out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
        }
        out
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .danger_accept_invalid_certs(true) // v3.3.7: favicon 是公开资源，放行自签证书站点
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(&url)
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36",
        )
        .send()
        .await
        .map_err(|e| format!("request failed: {}", e))?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let mime = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
        .unwrap_or_default();
    let bytes = resp.bytes().await.map_err(|e| format!("read body failed: {}", e))?;
    if bytes.is_empty() || bytes.len() > 512 * 1024 {
        return Ok(None);
    }
    let m_png = bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]);
    let m_gif = bytes.starts_with(&[0x47, 0x49, 0x46, 0x38]);
    let m_jpg = bytes.starts_with(&[0xFF, 0xD8, 0xFF]);
    let m_ico = bytes.starts_with(&[0x00, 0x01, 0x00, 0x00]);
    if !(mime.starts_with("image/") || m_png || m_gif || m_jpg || m_ico) {
        return Ok(None); // HTML 劫持页/非图片内容
    }
    let mime = if mime.starts_with("image/") {
        mime
    } else if m_png {
        "image/png".to_string()
    } else if m_gif {
        "image/gif".to_string()
    } else if m_jpg {
        "image/jpeg".to_string()
    } else {
        "image/x-icon".to_string()
    };
    Ok(Some(format!("data:{};base64,{}", mime, b64_std(&bytes))))
}

/// Android SAF 另存为（v3.0.5）：把字节写入应用缓存临时文件，供 SafSaveActivity 流式拷贝
#[tauri::command]
async fn saf_temp_write(app: tauri::AppHandle, bytes: Vec<u8>) -> Result<String, String> {
    use std::io::Write;
    let dir = app
        .path()
        .cache_dir()
        .map_err(|e: tauri::Error| e.to_string())?;
    let _ = std::fs::create_dir_all(&dir);
    let p = dir.join("passbook-saf.tmp");
    let mut f = std::fs::File::create(&p).map_err(|e| e.to_string())?;
    f.write_all(&bytes).map_err(|e| e.to_string())?;
    Ok(p.to_string_lossy().into_owned())
}
/// 导出：保存对话框选择目标位置，复制当前数据库文件过去
#[tauri::command]
async fn export_db(app: AppHandle, src_path: String) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("导出数据库副本")
        .set_file_name("passwords.db")
        .add_filter("SQLite 数据库", &["db"])
        .save_file(move |f| {
            let _ = tx.send(f.and_then(|fp| match fp {
                FilePath::Path(p) => Some(p),
                _ => None,
            }));
        });
    let dest = rx.await.unwrap_or(None);
    if let Some(dest) = dest {
        fs::copy(&src_path, &dest).map_err(|e| e.to_string())?;
        Ok(Some(dest.to_string_lossy().to_string()))
    } else {
        Ok(None)
    }
}

/// 导出 JSON 备份：保存对话框选择位置并写入文本
#[tauri::command]
async fn export_json(app: AppHandle, contents: String) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("导出 JSON 备份")
        .set_file_name("passbook-backup.json")
        .add_filter("JSON 文件", &["json"])
        .save_file(move |f| {
            let _ = tx.send(f.and_then(|fp| match fp {
                FilePath::Path(p) => Some(p),
                _ => None,
            }));
        });
    let dest = rx.await.unwrap_or(None);
    if let Some(dest) = dest {
        fs::write(&dest, &contents).map_err(|e| e.to_string())?;
        Ok(Some(dest.to_string_lossy().to_string()))
    } else {
        Ok(None)
    }
}

/// 导入：打开对话框选择文件（.db/.csv/.json/.txt），读取字节返回给前端解析
#[tauri::command]
async fn pick_import_db(app: AppHandle) -> Result<Option<ImportFile>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("选择要导入的文件")
        .add_filter("密码本支持的数据文件", &["db", "csv", "json", "txt"])
        .pick_file(move |f| {
            let _ = tx.send(f.and_then(|fp| match fp {
                FilePath::Path(p) => Some(p),
                _ => None,
            }));
        });
    let picked = rx.await.unwrap_or(None);
    if let Some(p) = picked {
        let bytes = fs::read(&p).map_err(|e| e.to_string())?;
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        Ok(Some(ImportFile {
            name,
            b64: {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD.encode(&bytes)
            },
        }))
    } else {
        Ok(None)
    }
}

/// 导入文件载荷：文件名 + base64 字节（v4.1.1 改 b64，避免大文件 JSON 数字数组 IPC）
#[derive(serde::Serialize)]
struct ImportFile {
    name: String,
    b64: String,
}

/// 前端诊断日志（转发到 stderr）
#[tauri::command]
fn log_front(msg: String) {
    eprintln!("[front] {msg}");
}

/// 全局中止标志：AI 流式输出时用户点击「停止」，
/// 前端 invoke agent_abort()，agent_http_stream 循环退出并 emit done。
static AGENT_ABORT: AtomicBool = AtomicBool::new(false);

#[tauri::command]
fn agent_abort() {
    AGENT_ABORT.store(true, Ordering::SeqCst);
}

/// 注入到每个页面的诊断脚本：把页面错误报回 Rust 侧（仅桌面端注入）
#[cfg(desktop)]
const DIAG_SCRIPT: &str = r#"
(function () {
  var send = function (m) {
    try { window.__TAURI_INTERNALS__.invoke('log_front', { msg: m }); } catch (e) {}
  };
  window.addEventListener('error', function (e) {
    send('onerror: ' + (e.message || '(no message)') + ' at ' + (e.filename || '') + ':' + (e.lineno || 0) + (e.error && e.error.stack ? '\n' + e.error.stack : ''));
  });
  window.addEventListener('unhandledrejection', function (e) {
    send('unhandledrejection: ' + (e.reason && (e.reason.message || e.reason) ));
  });
  window.addEventListener('DOMContentLoaded', function () {
    send('DOMContentLoaded url=' + location.href + ' readyState=' + document.readyState);
  });
  setTimeout(function () {
    send('init-script ok url=' + location.href + ' hasTAURI=' + (!!window.__TAURI__) + ' hasINTERNALS=' + (!!window.__TAURI_INTERNALS__));
  }, 1500);
})();
"#;

/// AI 助理 HTTP 代理：桌面版 WebView 无 CORS 限制地访问用户配置的 OpenAI 兼容渠道
#[derive(serde::Serialize)]
struct AgentHttpResponse {
    status: u16,
    body: String,
}

#[tauri::command]
async fn agent_http(
    url: String,
    method: String,
    headers: serde_json::Value,
    body: Option<String>,
) -> Result<AgentHttpResponse, String> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err("仅支持 http(s) 地址".into());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;
    let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let mut req = client.request(m, &url);
    if let Some(map) = headers.as_object() {
        for (k, v) in map {
            if let Some(vs) = v.as_str() {
                req = req.header(k.as_str(), vs);
            }
        }
    }
    if let Some(b) = body {
        req = req.body(b);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    Ok(AgentHttpResponse { status, body: text })
}

/// AI 助理 HTTP 流式代理：逐块读取响应并通过 Tauri 事件推给前端（SSE 流式输出）。
/// 事件：agent-stream-status(状态码) / agent-stream-chunk(文本块) / agent-stream-done / agent-stream-error(错误文本)
#[tauri::command]
async fn agent_http_stream(
    app: tauri::AppHandle,
    url: String,
    method: String,
    headers: serde_json::Value,
    body: Option<String>,
) -> Result<(), String> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err("仅支持 http(s) 地址".into());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|e| e.to_string())?;
    let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let mut req = client.request(m, &url);
    if let Some(map) = headers.as_object() {
        for (k, v) in map {
            if let Some(vs) = v.as_str() {
                req = req.header(k.as_str(), vs);
            }
        }
    }
    if let Some(b) = body {
        req = req.body(b);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            let _ = app.emit("agent-stream-error", e.to_string());
            return Err(e.to_string());
        }
    };
    let status = resp.status().as_u16();
    let _ = app.emit("agent-stream-status", status);
    if !resp.status().is_success() {
        let err_text = resp.text().await.unwrap_or_default();
        let _ = app.emit("agent-stream-error", err_text);
        return Ok(());
    }
    // 重置中止标志：本轮取消不干扰后续请求
    AGENT_ABORT.store(false, Ordering::SeqCst);
    // 增量 UTF-8 解码：网络分块可能从多字节字符中间切开，
    // 不能直接 String::from_utf8(整块)（失败会整块丢弃 → 手机端"不流式"）。
    let mut pending: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        // 用户点击「停止」时提前退出
        if AGENT_ABORT.load(Ordering::SeqCst) {
            break;
        }
        match chunk {
            Ok(bytes) => {
                pending.extend_from_slice(&bytes);
                // 找出最长的完整 UTF-8 前缀（第一个无效字节之前都是合法前缀）
                let valid = match std::str::from_utf8(&pending) {
                    Ok(_) => pending.len(),
                    Err(e) => e.valid_up_to(),
                };
                if valid > 0 {
                    let s = String::from_utf8_lossy(&pending[..valid]).to_string();
                    let _ = app.emit("agent-stream-chunk", s);
                    pending.drain(..valid);
                }
            }
            Err(e) => {
                let _ = app.emit("agent-stream-error", e.to_string());
                return Ok(());
            }
        }
    }
    // 流结束：flush 剩余字节（正常时尾部是完整字符；异常时用 lossy 兜底）
    if !pending.is_empty() {
        let s = String::from_utf8_lossy(&pending).to_string();
        let _ = app.emit("agent-stream-chunk", s);
    }
    let _ = app.emit("agent-stream-done", ());
    Ok(())
}

// mobile 入口宏：生成 Android 端 Rust.create() 等所需的 JNI 符号，缺失会导致启动即闪退
//（windows_subsystem 已在 main.rs 以 crate 级别设置，不需要在此重复）

/* ---------------- v4.9.0 自动更新 ----------------
 * 桌面：tauri-plugin-updater（端点 GitHub Releases latest.json，passive 安装，安装器自动重启）
 * Android：GitHub API 查最新 Release → 流式下载 APK 到 cache/filehub_tmp → 原生桥 ACTION_VIEW 安装
 * 私有仓期间：token 以 Authorization 头随检查与下载请求（updater 构建器级 header 两处同生效）
 * 代理策略：先按设置（默认直连），网络层失败自动回退 http://127.0.0.1:7890 重试一次
 */

#[derive(serde::Serialize)]
struct UpdateInfo {
    version: String,
    notes: Option<String>,
    date: Option<String>,
}

#[derive(serde::Serialize)]
struct ReleaseInfo {
    tag: String,
    name: Option<String>,
    notes: Option<String>,
    apk_url: Option<String>,
    apk_size: u64,
    html_url: String,
}

/// 暂存待安装更新（update_check 成功后由 update_download_install 消费）
struct PendingUpdate(std::sync::Mutex<Option<tauri_plugin_updater::Update>>);

/// 当前应用版本（前端与 Release tag 比较用）
#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// 桌面：构建 Updater（代理 / 超时）——v4.9.1 起仓库公开，端点固定为配置默认
/// （github.com/releases/latest/download/latest.json，公开仓直链免认证可用）；
/// 私有仓 token/assets-API 兼容层已随仓库转公开移除（历史实现见 v4.9.0 tag）。
#[cfg(desktop)]
fn build_updater(
    app: &AppHandle,
    proxy: Option<&str>,
) -> Result<tauri_plugin_updater::Updater, String> {
    use tauri_plugin_updater::UpdaterExt;
    let mut b = app.updater_builder().timeout(std::time::Duration::from_secs(30));
    if let Some(p) = proxy.map(str::trim).filter(|s| !s.is_empty()) {
        let url: tauri::Url = p.parse().map_err(|e| format!("代理地址无效: {e}"))?;
        b = b.proxy(url);
    }
    b.build().map_err(|e| e.to_string())
}

/// GitHub API：取最新 Release 原始 JSON（UA 必带；代理可空）
async fn gh_latest_release(proxy: Option<String>) -> Result<Option<serde_json::Value>, String> {
    let mut b = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .user_agent("passbook-updater");
    if let Some(p) = proxy.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        b = b.proxy(reqwest::Proxy::all(p).map_err(|e| e.to_string())?);
    }
    let client = b.build().map_err(|e| e.to_string())?;
    let resp = client
        .get("https://api.github.com/repos/rem-sy/passbook/releases/latest")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    match status {
        200 => Ok(Some(serde_json::from_str(&text).map_err(|e| format!("Release 响应解析失败: {e}"))?)),
        404 => Ok(None),
        403 => Err("GitHub API 限流（403），稍后再试".into()),
        _ => Err(format!("GitHub API 返回 {status}")),
    }
}

#[cfg(desktop)]
async fn check_with(
    app: &AppHandle,
    proxy: Option<String>,
) -> Result<Option<tauri_plugin_updater::Update>, String> {
    let updater = build_updater(app, proxy.as_deref())?;
    updater.check().await.map_err(|e| e.to_string())
}

/// 桌面：检查更新（updater 插件全链路：latest.json + 验签比较）；None = 已是最新
#[cfg(desktop)]
#[tauri::command]
async fn update_check(
    app: AppHandle,
    state: tauri::State<'_, PendingUpdate>,
    proxy: Option<String>,
) -> Result<Option<UpdateInfo>, String> {
    let res = check_with(&app, proxy.clone()).await;
    let update = match res {
        Ok(u) => u,
        Err(e) => {
            // 未自配代理时：任何检查失败（updater 插件会把网络错误包装成
            // 「Could not fetch a valid release JSON」等不含网络关键词的文案）都回退
            // 本机代理重试一次；重试也失败才报原错误
            if proxy.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_some() {
                return Err(e);
            }
            match check_with(&app, Some("http://127.0.0.1:7890".into())).await {
                Ok(u) => u,
                Err(_) => return Err(e),
            }
        }
    };
    match update {
        Some(u) => {
            let info = UpdateInfo {
                version: u.version.clone(),
                notes: u.body.clone(),
                date: u.date.map(|d| d.to_string()),
            };
            *state.0.lock().unwrap() = Some(u);
            Ok(Some(info))
        }
        None => {
            *state.0.lock().unwrap() = None;
            Ok(None)
        }
    }
}

/// 桌面：下载并安装（passive 模式；NSIS 安装完成后自动重启应用，本命令正常不返回）
#[cfg(desktop)]
#[tauri::command]
async fn update_download_install(
    app: AppHandle,
    state: tauri::State<'_, PendingUpdate>,
) -> Result<(), String> {
    // 短锁取出（MutexGuard 不能跨 await）
    let update = {
        let mut guard = state.0.lock().unwrap();
        guard.take().ok_or("没有待安装的更新（请先检查更新）")?
    };
    let app2 = app.clone();
    // v4.11.2 修复：updater 插件的 on_chunk 回调传的是「单分片长度」（updater.rs:735 on_chunk(chunk.len(), …)），
    // 不是累计下载量——此前直接透传导致进度条永远 0%、下载完跳 100%。这里自行累加后再发事件。
    let mut downloaded: u64 = 0;
    update
        .download_and_install(
            move |chunk_len, total| {
                downloaded += chunk_len as u64;
                let show_total = total.unwrap_or(0);
                let show_done = if show_total > 0 { downloaded.min(show_total) } else { downloaded };
                let _ = app2.emit("update-progress", serde_json::json!({ "downloaded": show_done, "total": show_total }));
            },
            || {},
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(not(desktop))]
#[tauri::command]
async fn update_check(
    _state: tauri::State<'_, PendingUpdate>,
    _proxy: Option<String>,
) -> Result<Option<UpdateInfo>, String> {
    Err("桌面版才支持自动安装更新，手机请用应用内下载".into())
}

#[cfg(not(desktop))]
#[tauri::command]
async fn update_download_install(_state: tauri::State<'_, PendingUpdate>) -> Result<(), String> {
    Err("桌面版才支持自动安装更新".into())
}

const APK_RELEASE_BASE: &str = "https://github.com/rem-sy/passbook/releases/download/";

fn release_apk_name(tag: &str) -> Option<String> {
    let version = tag.strip_prefix('v')?;
    let mut parts = version.split('.');
    for _ in 0..3 {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
    }
    if parts.next().is_some() {
        return None;
    }
    Some(format!("Passbook-Android-{version}-arm64.apk"))
}

fn versioned_apk_asset(url: &str) -> Option<&str> {
    let (tag, name) = url.strip_prefix(APK_RELEASE_BASE)?.split_once('/')?;
    (name == release_apk_name(tag)?).then_some(name)
}

#[cfg(test)]
mod apk_asset_tests {
    use super::{versioned_apk_asset, APK_RELEASE_BASE};

    #[test]
    fn binds_apk_to_the_release_version_and_repository() {
        let file = "Passbook-Android-4.13.4-arm64.apk";
        let url = format!("{APK_RELEASE_BASE}v4.13.4/{file}");
        assert_eq!(versioned_apk_asset(&url), Some(file));
        assert_eq!(versioned_apk_asset(&url.replace("v4.13.4/", "v4.13.2/")), None);
        assert_eq!(versioned_apk_asset(&url.replace("rem-sy/", "another-owner/")), None);
    }

    #[test]
    fn rejects_unversioned_prerelease_and_preset_apks() {
        for path in [
            "latest/Passbook-Android-4.13.4-arm64.apk",
            "v4.13.4-beta/Passbook-Android-4.13.4-arm64.apk",
            "v4.13.4/Passbook-Android-4.13.4-arm64-preset.apk",
        ] {
            assert_eq!(versioned_apk_asset(&format!("{APK_RELEASE_BASE}{path}")), None);
        }
    }
}

/// 双平台：GitHub API 查最新 Release（Android 主用；404 = 仓库无 Release）
#[tauri::command]
async fn update_query_latest(
    proxy: Option<String>,
) -> Result<Option<ReleaseInfo>, String> {
    async fn query(proxy: Option<String>) -> Result<Option<ReleaseInfo>, String> {
        let v = match gh_latest_release(proxy).await? {
            Some(v) => v,
            None => return Ok(None), // 无 Release
        };
        let tag = v["tag_name"].as_str().unwrap_or_default().trim().to_string();
        if tag.is_empty() {
            return Ok(None);
        }
        let mut apk_url = None;
        let mut apk_size = 0u64;
        if let Some(assets) = v["assets"].as_array() {
            for a in assets {
                let n = a["name"].as_str().unwrap_or_default();
                let url = a["browser_download_url"].as_str().unwrap_or_default();
                if release_apk_name(&tag).as_deref() == Some(n)
                    && url.strip_prefix(APK_RELEASE_BASE).and_then(|path| path.split_once('/')) == Some((&tag[..], n))
                {
                    apk_url = Some(url.to_string());
                    apk_size = a["size"].as_u64().unwrap_or(0);
                    break;
                }
            }
        }
        Ok(Some(ReleaseInfo {
            tag,
            name: v["name"].as_str().map(String::from),
            notes: v["body"].as_str().map(String::from),
            apk_url,
            apk_size,
            html_url: v["html_url"].as_str().unwrap_or_default().to_string(),
        }))
    }
    match query(proxy.clone()).await {
        Ok(x) => Ok(x),
        Err(e) => {
            // 网络层失败且未自配代理 → 回退本机代理
            let networkish = e.contains("timed out") || e.contains("request") || e.contains("dns") || e.contains("connect");
            if !networkish || proxy.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_some() {
                return Err(e);
            }
            query(Some("http://127.0.0.1:7890".into())).await.map_err(|_| e)
        }
    }
}

/// 双平台：流式下载 APK 到 <cache>/filehub_tmp/<版本化 APK 文件名>（FileProvider 覆盖路径），
/// 进度事件 update-progress {downloaded,total}；仅接受本仓 Release 资产地址
#[tauri::command]
async fn update_download_apk(
    app: AppHandle,
    url: String,
    proxy: Option<String>,
) -> Result<String, String> {
    let name = versioned_apk_asset(&url).ok_or("仅允许下载本仓库与发布标签匹配的 APK")?;
    let dir = app
        .path()
        .cache_dir()
        .map_err(|e| e.to_string())?
        .join("filehub_tmp");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dest = dir.join(name);

    async fn dl(
        app: &AppHandle,
        url: &str,
        dest: &std::path::Path,
        proxy: Option<String>,
    ) -> Result<(), String> {
        use std::io::Write;
        let mut b = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(600))
            .user_agent("passbook-updater");
        if let Some(p) = proxy.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            b = b.proxy(reqwest::Proxy::all(p).map_err(|e| e.to_string())?);
        }
        let client = b.build().map_err(|e| e.to_string())?;
        let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if status == 404 {
            return Err("下载地址 404（资产尚未发布或已删除）".into());
        }
        if status >= 400 {
            return Err(format!("下载失败（HTTP {status}）"));
        }
        let total = resp.content_length();
        let mut file = tempfile::NamedTempFile::new_in(dest.parent().ok_or("下载目录无效")?)
            .map_err(|e| e.to_string())?;
        let mut stream = resp.bytes_stream();
        let mut done: u64 = 0;
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| e.to_string())?;
            file.write_all(&bytes).map_err(|e| e.to_string())?;
            done += bytes.len() as u64;
            let _ = app.emit("update-progress", serde_json::json!({ "downloaded": done, "total": total }));
        }
        if done == 0 || total.is_some_and(|size| size != done) {
            return Err("APK 下载不完整".into());
        }
        file.persist(dest).map_err(|e| e.to_string())?;
        Ok(())
    }

    match dl(&app, &url, &dest, proxy.clone()).await {
        Ok(()) => Ok(dest.to_string_lossy().to_string()),
        Err(e) => {
            let networkish = e.contains("timed out") || e.contains("request") || e.contains("dns") || e.contains("connect");
            if !networkish || proxy.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_some() {
                return Err(e);
            }
            dl(&app, &url, &dest, Some("http://127.0.0.1:7890".into()))
                .await
                .map_err(|_| e)?;
            Ok(dest.to_string_lossy().to_string())
        }
    }
}

/// 重启应用（桌面更新安装后的手动重启入口；Windows passive 安装通常自动重启，此命令兜底）
#[tauri::command]
fn update_restart(app: AppHandle) {
    app.restart();
}

/* ---------------- 生物识别解锁（v2.6.0） ----------------
 * 桌面：Windows Hello（UserConsentVerifier，指纹/面容/系统 PIN）
 * Android：不经 Rust——前端直接调 RustWebView 注入的 __passbook_bio JS 桥
 */
#[tauri::command]
async fn bio_available() -> bool {
    #[cfg(windows)]
    {
        return windows_hello::available();
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[tauri::command]
async fn bio_prompt(reason: String) -> Result<bool, String> {
    #[cfg(windows)]
    {
        let _ = reason;
        return windows_hello::prompt();
    }
    #[cfg(not(windows))]
    {
        let _ = reason;
        Err("当前平台不支持生物识别".into())
    }
}

#[cfg(windows)]
mod windows_hello {
    // Windows Hello：UserConsentVerifier 只验证「设备持有者身份」，不产生任何密钥材料
    use windows::Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier};

    /// windows 0.61 未暴露可用性查询；假定可用，未配置 Hello 时由 prompt 的结果枚举兜底
    pub fn available() -> bool {
        true
    }

    pub fn prompt() -> Result<bool, String> {
        // .get() 阻塞等待用户完成验证（命令在 tauri 线程池执行，不卡 UI）
        let op = UserConsentVerifier::RequestVerificationAsync(
            &windows::core::HSTRING::from("解锁密码本"),
        )
        .map_err(|e| format!("Windows Hello 调用失败: {e}"))?;
        let r = op.get().map_err(|e| format!("Windows Hello 失败: {e}"))?;
        Ok(matches!(r, UserConsentVerificationResult::Verified))
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                // 拖动无边框窗口可能暂时切换焦点。仅显式关闭时收起快捷面板。
                if window.label() == "quick" {
                    api.prevent_close();
                    quick_panel_hide(window.app_handle().clone());
                    return;
                }
                // v4.10.0：主窗关闭默认最小化到托盘（设置可改为直接退出）
                if window.label() == "main" {
                    let to_tray = window
                        .app_handle()
                        .try_state::<CloseToTray>()
                        .map(|t| t.0.load(Ordering::Relaxed))
                        .unwrap_or(true);
                    if to_tray {
                        api.prevent_close();
                        if window.hide().is_ok() {
                            let _ = window.emit_to("main", "vault-window-hidden", ());
                        }
                    }
                }
            }
        })
        .setup(|app| {
            // 应用数据根目录：优先 PASSBOOK_DATA_DIR 环境变量；
            // 桌面端未设置时默认用 exe 所在目录（便携式，不写 C 盘）；
            //   若 exe 目录不可写（如装在 Program Files），则回退系统 app data。
            // Android 用应用内部存储（不涉及 C 盘）。
            #[cfg(desktop)]
            let root = {
                let from_env = std::env::var_os("PASSBOOK_DATA_DIR").map(PathBuf::from);
                let exe_dir = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.to_path_buf()));
                if let Some(dir) = from_env.or(exe_dir) {
                    let probe = dir.join(".pbwrite-test");
                    if std::fs::write(&probe, b"1").is_ok() {
                        let _ = std::fs::remove_file(&probe);
                        dir
                    } else {
                        app.path().app_data_dir().map_err(|e| e.to_string())?
                    }
                } else {
                    app.path().app_data_dir().map_err(|e| e.to_string())?
                }
            };
            #[cfg(mobile)]
            let root = match std::env::var_os("PASSBOOK_DATA_DIR") {
                Some(dir) => PathBuf::from(dir),
                None => app.path().app_data_dir().map_err(|e| e.to_string())?,
            };
            std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
            app.manage(DataRoot(root.clone()));

            // 主窗口：桌面与移动端都显式创建（移动端挂到当前 Activity 上）
            #[allow(unused_mut)]
            let mut wb = tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::default())
                .title("密码本");

            // 桌面端专属：尺寸/居中 + WebView2 数据收敛到应用专属目录
            #[cfg(desktop)]
            {
                let wv_dir = root.join("webview2");
                std::fs::create_dir_all(&wv_dir).map_err(|e| e.to_string())?;
                std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", &wv_dir);
                wb = wb
                    .inner_size(1000.0, 720.0)
                    .min_inner_size(520.0, 600.0)
                    .center()
                    .data_directory(wv_dir)
                    .initialization_script(DIAG_SCRIPT);
            }

            match wb.build() {
                Ok(w) => { eprintln!("[passbook] window created: {}", w.label()); }
                Err(e) => { eprintln!("[passbook] window build error: {e}"); return Err(e.to_string().into()); }
            }

            // v4.10.0：系统托盘（桌面专属）——左键点图标开主界面；菜单：打开 / 快捷面板 / 记一条 / 锁定 / 退出
            #[cfg(desktop)]
            {
                use tauri::menu::{Menu, MenuItem};
                use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

                let open = MenuItem::with_id(app, "open", "打开密码本", true, None::<&str>)?;
                let quick = MenuItem::with_id(app, "quick", "快捷面板 (Alt+P)", true, None::<&str>)?;
                let note = MenuItem::with_id(app, "note", "记一条（剪贴板）", true, None::<&str>)?;
                let lock = MenuItem::with_id(app, "lock", "锁定", true, None::<&str>)?;
                let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&open, &quick, &note, &lock, &quit])?;

                let tray = TrayIconBuilder::with_id("main-tray")
                    .icon(app.default_window_icon().cloned().ok_or("无应用图标")?)
                    .tooltip("密码本")
                    .menu(&menu)
                    .show_menu_on_left_click(false)
                    .on_menu_event(|app, event| match event.id().as_ref() {
                        "open" => {
                            if let Some(w) = app.get_webview_window("main") {
                                let _ = w.unminimize();
                                let _ = w.show();
                                let _ = w.set_focus();
                            }
                        }
                        "quick" => quick_panel_toggle(app),
                        "note" => {
                            // 与随手记快捷键同管线：读剪贴板 → 弹主窗 → 前端确认入库
                            use tauri_plugin_clipboard_manager::ClipboardExt;
                            #[cfg(windows)]
                            {
                                use base64::Engine as _;
                                let text = app.clipboard().read_text().ok().unwrap_or_default();
                                if text.trim().is_empty() {
                                    if let Some(w) = app.get_webview_window("main") {
                                        let _ = w.show();
                                        let _ = w.set_focus();
                                    }
                                } else {
                                    if let Some(w) = app.get_webview_window("main") {
                                        let _ = w.unminimize();
                                        let _ = w.show();
                                        let _ = w.set_focus();
                                    }
                                    let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
                                    let _ = app.emit("quicknote-clip", b64);
                                }
                            }
                            #[cfg(not(windows))]
                            {
                                if let Some(w) = app.get_webview_window("main") {
                                    let _ = w.show();
                                    let _ = w.set_focus();
                                }
                            }
                        }
                        "lock" => {
                            let _ = app.emit("pb-lock", ()); // 前端 doAutoLock（未启用 PIN 则无操作）
                        }
                        "quit" => {
                            app.exit(0);
                        }
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event
                        {
                            let app = tray.app_handle().clone();
                            if let Some(w) = app.get_webview_window("main") {
                                let _ = w.unminimize();
                                let _ = w.show();
                                let _ = w.set_focus();
                            }
                        }
                    })
                    .build(app)?;
                tray.set_visible(true).ok();
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_default_db_path,
            read_db_file,
            read_db_file_b64,
            write_db_file,
            write_db_file_b64,
            pick_db_path,
            export_db,
            export_json,
            pick_import_db,
            get_backups_dir,
            list_dir_files,
            delete_file,
            export_bytes,
            saf_temp_write,
            favicon_fetch,
            agent_http,
            agent_http_stream,
            agent_abort,
            log_front,
            bio_available,
            bio_prompt,
            read_pending_notes,
            read_pending_files,
            set_quicknote_shortcut,
            set_quickpanel_shortcut,
            quick_panel_hide,
            quick_panel_open_main,
            quick_panel_apply_size,
            quick_panel_save_size,
            set_tray_mode,
            clipboard_write_png,
            get_autostart,
            set_autostart,
            get_files_store_dir,
            store_blob_write_b64,
            store_blob_read_b64,
            store_blob_exists,
            store_blob_delete,
            store_blob_list,
            pick_files,
            read_file_bytes_b64,
            filehub_temp_write_b64,
            shell_open,
            export_bytes_b64,
            app_version,
            update_check,
            update_download_install,
            update_query_latest,
            update_download_apk,
            update_restart
        ]);

    // v4.9.0 自动更新：updater 插件仅桌面；PendingUpdate 状态全平台托管（非桌面命令为 stub）
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    let builder = builder.manage(PendingUpdate(std::sync::Mutex::new(None)));

    // v4.11.0：开机自启动（仅桌面；Windows 写当前用户注册表 Run 项）
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_autostart::init(
        tauri_plugin_autostart::MacosLauncher::LaunchAgent,
        None,
    ));

    // v4.10.0：托盘/快捷面板状态（CloseToTray 全平台托管，移动端命令为 no-op；默认最小化到托盘）
    let builder = builder.manage(CloseToTray(AtomicBool::new(true)));
    #[cfg(windows)]
    let builder = builder.manage(RegisteredShortcuts(std::sync::Mutex::new(
        std::collections::HashMap::new(),
    )));

    // v4.3.0：桌面随手记——全局快捷键 + 剪贴板读取（仅 Windows 桌面构建）
    #[cfg(windows)]
    let builder = builder
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_clipboard_manager::init());

    // 单实例（重复启动聚焦已有窗口）仅桌面端可用
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
        }
    }));

    builder
        .run(tauri::generate_context!())
        .expect("error while running passbook desktop");
}
