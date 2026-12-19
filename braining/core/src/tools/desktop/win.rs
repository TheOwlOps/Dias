use super::*;
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, POINT},
    System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    },
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

struct Window {
    handle: isize,
    pid: u32,
    title: String,
    process: String,
}

fn windows() -> Result<Vec<Window>, ToolError> {
    unsafe extern "system" fn collect(h: HWND, data: isize) -> i32 {
        let mut text = [0; 512];
        if IsWindowVisible(h) == 0 {
            return 1;
        }
        let n = GetWindowTextW(h, text.as_mut_ptr(), text.len() as i32);
        if n <= 0 {
            return 1;
        }
        let title = String::from_utf16_lossy(&text[..n as usize]);
        let mut pid = 0;
        GetWindowThreadProcessId(h, &mut pid);
        let mut process = String::new();
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if !p.is_null() {
            let mut len = text.len() as u32;
            if QueryFullProcessImageNameW(p, 0, text.as_mut_ptr(), &mut len) != 0 {
                let path = String::from_utf16_lossy(&text[..len as usize]);
                process = std::path::Path::new(&path)
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
            }
            CloseHandle(p);
        }
        // EnumWindows calls us synchronously while the caller owns this Vec.
        (*(data as *mut Vec<Window>)).push(Window {
            handle: h as isize,
            pid,
            title,
            process,
        });
        1
    }
    let mut out = Vec::new();
    if unsafe { EnumWindows(Some(collect), &mut out as *mut Vec<Window> as isize) } == 0 {
        return Err(ToolError::Other("cannot enumerate windows".into()));
    }
    Ok(out)
}

pub(super) async fn control(
    action: &str,
    title: &str,
    pid: Option<u64>,
) -> Result<Value, ToolError> {
    let needle = title.to_lowercase();
    let mut matches = windows()?.into_iter().filter(|w| {
        pid.is_none_or(|p| p == u64::from(w.pid)) && w.title.to_lowercase().contains(&needle)
    });
    if action == "list" {
        let rows: Vec<_> = matches
            .take(40)
            .map(|w| json!({"pid":w.pid,"title":w.title,"process":w.process}))
            .collect();
        return Ok(json!({"windows": rows}));
    }
    if title.is_empty() && pid.is_none() {
        return Err(ToolError::InvalidArgs("provide title or pid".into()));
    }
    let w = matches
        .next()
        .ok_or_else(|| ToolError::Other("no matching window found".into()))?;
    unsafe {
        let h = w.handle as HWND;
        match action {
            "minimize" => {
                ShowWindowAsync(h, SW_MINIMIZE);
            }
            "maximize" => {
                ShowWindowAsync(h, SW_MAXIMIZE);
            }
            _ if IsIconic(h) != 0 => {
                ShowWindowAsync(h, SW_RESTORE);
            }
            _ => {}
        }
        if action != "minimize" {
            SetForegroundWindow(h);
        }
    }
    for _ in 0..10 {
        let done = unsafe {
            let h = w.handle as HWND;
            match action {
                "minimize" => IsIconic(h) != 0,
                "maximize" => IsZoomed(h) != 0,
                _ => GetForegroundWindow() == h && IsIconic(h) == 0,
            }
        };
        if done {
            return Ok(
                json!({"ok":true,"action":action,"pid":w.pid,"title":w.title,"process":w.process}),
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err(ToolError::Other(format!(
        "Windows did not confirm {action}"
    )))
}

// ponytail: localized titles may not match Start names; use AppUserModelID if more coverage is needed.
fn app_window<'a>(list: &'a [Window], name: &str) -> Option<&'a Window> {
    list.iter().find(|w| {
        w.process.eq_ignore_ascii_case(name)
            || w.title.eq_ignore_ascii_case(name)
            || w.title
                .rsplit_once(" - ")
                .is_some_and(|(_, app)| app.eq_ignore_ascii_case(name))
    })
}

// Only installed names and IDs are shared. Never cache window titles, handles or bot policy.
async fn start_catalog() -> Result<Arc<Vec<Value>>, ToolError> {
    // Session warm-up and the first command must share one Get-StartApps process.
    static CACHE: tokio::sync::Mutex<Option<(std::time::Instant, Arc<Vec<Value>>)>> =
        tokio::sync::Mutex::const_new(None);
    let mut cache = CACHE.lock().await;
    if let Some((at, rows)) = cache.as_ref() {
        if at.elapsed() < Duration::from_secs(60) {
            return Ok(rows.clone());
        }
    }
    let raw = run_powershell(
        "$ErrorActionPreference='Stop'; ConvertTo-Json -Compress -InputObject @(Get-StartApps | Select-Object Name,AppID)",
        &[],
    ).await?;
    let rows = Arc::new(
        serde_json::from_str::<Vec<Value>>(&raw)
            .map_err(|_| ToolError::Other("invalid Start catalog".into()))?,
    );
    *cache = Some((std::time::Instant::now(), rows.clone()));
    Ok(rows)
}

pub(crate) async fn warm_apps() {
    if check_desktop_permission_at(&dias_home_dir(), "windows").is_ok() {
        let _ = start_catalog().await;
    }
}

pub(super) async fn open(args: &Value) -> Result<Value, ToolError> {
    let names = start_names(args)?;
    let progress = |index: usize, status: &str| {
        let mut state = skydive_state().lock().unwrap();
        if state
            .0
            .active_for(super::super::browser::context_bot_id().as_deref())
        {
            state.0.app_progress = Some(json!({
                "name": names[index], "index": index + 1, "total": names.len(), "status": status, "at": now_epoch_millis() as u64
            }));
        }
    };
    let mut status = vec!["unresolved"; names.len()];
    check_desktop_permission_at(&dias_home_dir(), "windows")?;
    let catalog = start_catalog().await?;
    let existing = windows()?;
    for (i, name) in names.iter().enumerate() {
        if crate::harness::cancel::is_cancelled() {
            break;
        }
        check_desktop_permission("windows")?;
        progress(i, "opening");
        // Resolve only from Start. No model-supplied command, argument or path.
        let mut found = catalog.iter().filter(|app| {
            app["Name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        });
        if let Some(id) = found
            .next()
            .and_then(|app| app["AppID"].as_str())
            .filter(|_| found.next().is_none())
        {
            if is_desktop_paused() || crate::harness::cancel::is_cancelled() {
                break;
            }
            if let Some(w) = app_window(&existing, name) {
                let h = w.handle as HWND;
                unsafe {
                    if IsIconic(h) != 0 {
                        ShowWindowAsync(h, SW_RESTORE);
                    }
                    SetForegroundWindow(h);
                }
                status[i] = "unverified";
                continue;
            }
            let root = std::env::var_os("SystemRoot")
                .ok_or_else(|| ToolError::Other("missing SystemRoot".into()))?;
            let mut cmd = Command::new(std::path::PathBuf::from(root).join("explorer.exe"));
            cmd.arg(format!(r"shell:AppsFolder\{id}"));
            status[i] = if cmd.spawn().is_ok() {
                "unverified"
            } else {
                "error"
            };
        }
    }
    // Launch in order, but share one deadline and one window snapshot per poll.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while status.contains(&"unverified")
        && !is_desktop_paused()
        && !crate::harness::cancel::is_cancelled()
    {
        let list = windows()?;
        for (i, name) in names.iter().enumerate() {
            if status[i] == "unverified"
                && app_window(&list, name)
                    .is_some_and(|w| unsafe { IsIconic(w.handle as HWND) == 0 })
            {
                status[i] = "visible";
                progress(i, "visible");
            }
        }
        if !status.contains(&"unverified") || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    let results: Vec<_> = names
        .iter()
        .zip(&status)
        .map(|(name, s)| json!({"name":name,"status":s}))
        .collect();
    progress(names.len() - 1, status[names.len() - 1]);
    Ok(json!({"apps":results,"ok":status.iter().all(|s| *s=="visible")}))
}

pub(super) async fn pointer(x: i32, y: i32, action: &str, delta: i32) -> Result<(), ToolError> {
    let events: &[u32] = match action {
        "move" => &[],
        "click" | "double_click" => &[MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP],
        "right_click" => &[MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP],
        "scroll" => &[MOUSEEVENTF_WHEEL],
        _ => return Err(ToolError::InvalidArgs("unknown pointer action".into())),
    };
    if unsafe { SetPhysicalCursorPos(x, y) } == 0 {
        return Err(ToolError::Other("cursor move failed".into()));
    }
    for round in 0..=usize::from(action == "double_click") {
        tokio::time::sleep(Duration::from_millis(if round == 0 { 16 } else { 60 })).await;
        let mut pt = POINT::default();
        if unsafe { GetPhysicalCursorPos(&mut pt) } == 0
            || pt.x != x
            || pt.y != y
            || is_desktop_paused()
            || crate::harness::cancel::is_cancelled()
        {
            return Err(ToolError::Blocked("pointer moved or control paused".into()));
        }
        let inputs: Vec<_> = events
            .iter()
            .map(|&flags| INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: flags,
                        mouseData: if flags == MOUSEEVENTF_WHEEL {
                            (delta * 120) as u32
                        } else {
                            0
                        },
                        ..Default::default()
                    },
                },
            })
            .collect();
        if !inputs.is_empty()
            && unsafe {
                SendInput(
                    inputs.len() as u32,
                    inputs.as_ptr(),
                    std::mem::size_of::<INPUT>() as i32,
                )
            } != inputs.len() as u32
        {
            return Err(ToolError::Other("Windows rejected pointer input".into()));
        }
    }
    Ok(())
}

#[test]
fn matches_apps_without_matching_arbitrary_title_fragments() {
    let list = [Window {
        handle: 0,
        pid: 1,
        title: "Untitled - Paint".into(),
        process: "mspaint".into(),
    }];
    assert!(app_window(&list, "Paint").is_some());
    assert!(app_window(&list, "MSPaint").is_some());
    assert!(app_window(&list, "Untitled").is_none());
    assert!(app_window(&list, "Pai").is_none());
}

fn open_command(input: &str) -> Option<(Vec<String>, bool)> {
    let (_, instruction) = input.split_once("\n\nInstruction: ")?;
    // Only the panel's speed hint is inert for launching apps. Keep custom rules on the model path.
    let text = instruction
        .strip_prefix("Mouse/action speed: fast.\n\n")
        .unwrap_or(instruction)
        .trim()
        .trim_end_matches(['.', '!'])
        .to_lowercase();
    if text.contains(['\r', '\n']) {
        return None;
    }
    let (apps, vi) = if let Some(s) = text.strip_prefix("mở ") {
        (s.strip_prefix("ứng dụng ").unwrap_or(s), true)
    } else {
        (text.strip_prefix("open ")?, false)
    };
    let apps = apps
        .replace(" và ", ",")
        .replace(" and ", ",")
        .replace(" + ", ",");
    let args = json!({"apps": apps.split(',').take(9).collect::<Vec<_>>()});
    let names = start_names(&args)
        .ok()?
        .into_iter()
        .map(str::to_owned)
        .collect();
    Some((names, vi))
}

pub(crate) async fn quick_apps(input: &str) -> Option<(Vec<String>, bool)> {
    let (mut names, vi) = open_command(input)?;
    check_desktop_permission_at(&dias_home_dir(), "windows").ok()?;
    let catalog = start_catalog().await.ok()?;
    for name in &mut names {
        let mut matches = catalog
            .iter()
            .filter_map(|app| app["Name"].as_str())
            .filter(|n| n.to_lowercase() == *name);
        let exact = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        *name = exact.to_owned();
    }
    Some((names, vi))
}

#[test]
fn direct_open_only_accepts_plain_instructions() {
    let (names, vi) = open_command("brief\n\nInstruction: Mở Calculator và Paint.").unwrap();
    assert!(vi);
    assert_eq!(names, ["calculator", "paint"]);
    let fast =
        "brief\n\nInstruction: Mouse/action speed: fast.\n\nMở Calculator + Paint và Calculator";
    assert_eq!(open_command(fast).unwrap().0, names);
    assert!(
        open_command("brief\n\nInstruction: Owner custom instructions: wait\n\nOpen Paint")
            .is_none()
    );
    assert!(open_command("brief\n\nInstruction: Open C:\\Paint").is_none());
    assert!(open_command("brief\n\nInstruction: Open a,b,c,d,e,f,g,h,i").is_none());
    assert!(open_command("brief\n\nInstruction: TEACH MODE\n\nMở Paint").is_none());
    assert!(open_command("brief\n\nInstruction: Open Paint\nthen save").is_none());
    assert!(open_command("Mở Paint").is_none());
}

// Two periods per strip: animate by sliding the source, never repaint the whole desktop.
fn edge_pixels(length: i32, side: usize) -> Vec<u32> {
    let mut pixels = vec![0; (length * 2 * 10) as usize];
    for i in 0..length {
        let wave = (1.0 + (std::f32::consts::TAU * i as f32 / length as f32).cos()) * 0.5;
        for (d, alpha) in [255, 240, 180, 126, 88, 60, 38, 22, 12, 5]
            .into_iter()
            .enumerate()
        {
            let a = (alpha as f32 * (0.52 + 0.48 * wave)) as u32;
            let r = (172.0 - 118.0 * wave) as u32 * a / 255;
            let g = (116.0 + 116.0 * wave) as u32 * a / 255;
            let j = if side == 1 || side == 2 { 9 - d } else { d };
            for x in [i as usize, (i + length) as usize] {
                let k = if side % 2 == 0 {
                    j * length as usize * 2 + x
                } else {
                    x * 10 + j
                };
                pixels[k] = a << 24 | r << 16 | g << 8 | a;
            }
        }
    }
    pixels
}

#[test]
fn glow_wraps_and_fades_inward() {
    for side in 0..4 {
        let pixels = edge_pixels(32, side);
        let index = |i: usize, d: usize| {
            if side % 2 == 0 {
                d * 64 + i
            } else {
                i * 10 + d
            }
        };
        let outer = if side == 1 || side == 2 { 9 } else { 0 };
        assert_eq!(pixels[index(0, outer)], pixels[index(32, outer)]);
        assert!(pixels[index(0, outer)] > pixels[index(16, outer)]);
        assert!(pixels[index(0, 9 - outer)] >> 24 < 10);
    }
}

// The thread owns the HWND. Dropping the sender on completion, abort or panic retires it.
pub(crate) fn show_badge() -> Option<std::sync::mpsc::Sender<()>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::SIZE;
    use windows_sys::Win32::Graphics::Gdi::*;
    let (pixels, session, animate) = {
        let state = skydive_state().lock().unwrap();
        (state.0.badge.clone()?, state.0.started_ms, state.0.animate)
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let cancel = crate::harness::cancel::current();
    std::thread::Builder::new()
        .name("skydive-badge".into())
        .spawn(move || unsafe {
            let style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED;
            let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let hwnd = CreateWindowExW(
                style,
                windows_sys::w!("STATIC"),
                null(),
                WS_POPUP | 0x0e | 0x100, // SS_BITMAP | SS_NOTIFY: the whole pill pauses.
                (w - 240) / 2,
                16,
                240,
                48,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            if hwnd.is_null() {
                return;
            }
            let bmp = CreateBitmap(240, 48, 1, 32, pixels.as_ptr().cast());
            if !bmp.is_null() {
                SendMessageW(hwnd, STM_SETIMAGE, IMAGE_BITMAP as usize, bmp as isize);
                let region = CreateRoundRectRgn(0, 0, 241, 49, 48, 48);
                if SetWindowRgn(hwnd, region, 0) == 0 {
                    DeleteObject(region);
                }
                SetLayeredWindowAttributes(hwnd, 0, 248, LWA_ALPHA);
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let mut edges = Vec::new();
                for (side, (x, y, cx, cy)) in [
                    (0, 0, w, 10),
                    (w - 10, 10, 10, h - 20),
                    (0, h - 10, w, 10),
                    (0, 10, 10, h - 20),
                ]
                .into_iter()
                .enumerate()
                {
                    let length = cx.max(cy);
                    let edge = CreateWindowExW(
                        style | WS_EX_TRANSPARENT,
                        windows_sys::w!("STATIC"),
                        null(),
                        WS_POPUP,
                        x,
                        y,
                        cx,
                        cy,
                        null_mut(),
                        null_mut(),
                        null_mut(),
                        null(),
                    );
                    if edge.is_null() {
                        continue;
                    }
                    let data = edge_pixels(length, side);
                    let tile = CreateBitmap(
                        if side % 2 == 0 { 2 * cx } else { cx },
                        if side % 2 == 1 { 2 * cy } else { cy },
                        1,
                        32,
                        data.as_ptr().cast(),
                    );
                    let dc = CreateCompatibleDC(null_mut());
                    if tile.is_null() || dc.is_null() {
                        DeleteDC(dc);
                        DeleteObject(tile);
                        DestroyWindow(edge);
                        continue;
                    }
                    SelectObject(dc, tile);
                    edges.push((edge, dc, tile, SIZE { cx, cy }, side, length));
                }
                let blend = BLENDFUNCTION {
                    BlendOp: 0,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let start = std::time::Instant::now();
                let mut first = true;
                let mut msg = MSG::default();
                loop {
                    while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                        if msg.hwnd == hwnd && msg.message == WM_LBUTTONDOWN {
                            let state = skydive_state().lock().unwrap();
                            if state.0.active && state.0.started_ms == session {
                                set_desktop_paused(true);
                                if let Some(signal) = &cancel {
                                    signal.cancel();
                                }
                            }
                            continue;
                        }
                        DispatchMessageW(&msg);
                    }
                    if first || animate {
                        let phase = start.elapsed().as_millis() as i32 % 3200;
                        for &(edge, dc, _, size, side, length) in &edges {
                            let shift = phase * length / 3200;
                            let offset = if side < 2 { length - shift } else { shift };
                            let src = if side % 2 == 0 {
                                POINT { x: offset, y: 0 }
                            } else {
                                POINT { x: 0, y: offset }
                            };
                            UpdateLayeredWindow(
                                edge,
                                null_mut(),
                                null(),
                                &size,
                                dc,
                                &src,
                                0,
                                &blend,
                                ULW_ALPHA,
                            );
                            if first {
                                ShowWindow(edge, SW_SHOWNOACTIVATE);
                            }
                        }
                        first = false;
                    }
                    if !matches!(
                        rx.recv_timeout(Duration::from_millis(32)),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                    let state = skydive_state().lock().unwrap();
                    if is_desktop_paused() || !state.0.active || state.0.started_ms != session {
                        break;
                    }
                }
                for (edge, dc, tile, ..) in edges {
                    DestroyWindow(edge);
                    DeleteDC(dc);
                    DeleteObject(tile);
                }
                // Mouse takeover can fire before the user reaches Pause. Absorb that click.
                if is_desktop_paused() {
                    SetLayeredWindowAttributes(hwnd, 0, 156, LWA_ALPHA);
                    let until = std::time::Instant::now() + Duration::from_millis(1200);
                    while is_desktop_paused() && std::time::Instant::now() < until {
                        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                            DispatchMessageW(&msg);
                        }
                        std::thread::sleep(Duration::from_millis(16));
                    }
                }
                let old = SendMessageW(hwnd, STM_SETIMAGE, IMAGE_BITMAP as usize, 0);
                if old != 0 && old != bmp as isize {
                    DeleteObject(old as _);
                }
                DeleteObject(bmp);
            }
            DestroyWindow(hwnd);
        })
        .ok()?;
    Some(tx)
}
