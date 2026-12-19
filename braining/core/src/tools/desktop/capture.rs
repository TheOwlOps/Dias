use super::*;

const MAX_SCREENSHOTS_PER_BOT: usize = 20;

/// On-demand full-screen PNG capture encoded as base64 for the Live Desktop View API.
/// Bypassed by kill-switch ONLY for owner UI preview? No, owner UI preview is read-only
/// and safe even while bot desktop actions are paused.
pub async fn capture_owner_preview_base64() -> Result<Value, ToolError> {
    let tmp = std::env::temp_dir().join(format!(
        "dias_desktop_preview_{}_{}.png",
        std::process::id(),
        now_epoch_millis()
    ));
    let (width, height) = capture_screen_png(&tmp, None).await?;
    let bytes = std::fs::read(&tmp)?;
    let _ = std::fs::remove_file(&tmp);
    Ok(json!({
        "image_base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
        "mime": "image/png",
        "width": width,
        "height": height,
        "bytes": bytes.len(),
        "paused": is_desktop_paused(),
    }))
}

fn screenshot_dir_at(home: &Path, bot_id: &str) -> PathBuf {
    let safe: String = bot_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let safe = if safe.is_empty() { "default" } else { &safe };
    home.join("bots").join(safe).join("screenshots")
}

pub(crate) fn prune_desktop_screenshots(dir: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, SystemTime)> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("desktop_") && n.ends_with(".png"))
                .unwrap_or(false)
        })
        .map(|p| {
            let mtime = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            (p, mtime)
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by_key(|(_, ts)| *ts);
    let drop_n = files.len() - keep;
    for (p, _) in files.into_iter().take(drop_n) {
        let _ = std::fs::remove_file(p);
    }
}

// ---------------------------------------------------------------------------
// desktop_screenshot
// ---------------------------------------------------------------------------

pub struct DesktopScreenshot;

#[async_trait]
impl Tool for DesktopScreenshot {
    fn name(&self) -> &str {
        "desktop_screenshot"
    }

    fn description(&self) -> &str {
        "Capture a DPI-aware PNG screenshot of the local OS desktop (full primary monitor, or an \
         optional crop `x`, `y`, `width`, `height`) so pixel coordinates match `desktop_click` 1:1 \
         on HiDPI displays. Pass `question` to run Dias's built-in Vision model on the capture in \
         the same call."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "x": { "type": "integer", "description": "Optional crop left pixel." },
                "y": { "type": "integer", "description": "Optional crop top pixel." },
                "width": { "type": "integer", "description": "Optional crop width in pixels." },
                "height": { "type": "integer", "description": "Optional crop height in pixels." },
                "question": {
                    "type": "string",
                    "description": "Optional visual question to analyze the captured desktop screenshot immediately."
                }
            },
            "required": [],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        check_desktop_permission("screenshot")?;
        let bot_id = current_bot_id();
        let dir = screenshot_dir_at(&dias_home_dir(), &bot_id);
        std::fs::create_dir_all(&dir)?;
        let out_path = dir.join(format!("desktop_{}.png", now_epoch_millis()));

        let crop = match (
            args.get("x"),
            args.get("y"),
            args.get("width"),
            args.get("height"),
        ) {
            (Some(_), Some(_), Some(_), Some(_)) => Some((
                parse_screen_coord(&args, "x")?,
                parse_screen_coord(&args, "y")?,
                parse_screen_coord(&args, "width")?.max(1),
                parse_screen_coord(&args, "height")?.max(1),
            )),
            _ => None,
        };

        let (width, height) = capture_screen_png(&out_path, crop).await?;
        prune_desktop_screenshots(&dir, MAX_SCREENSHOTS_PER_BOT);
        let bytes = std::fs::read(&out_path)?;
        let mut resp = json!({
            "path": out_path.display().to_string(),
            "width": width,
            "height": height,
            "bytes": bytes.len(),
            "format": "png",
            "dpi_aware": true,
        });
        let question = opt_str(&args, "question", "").trim();
        if !question.is_empty() {
            let analysis =
                crate::tools::vision::analyze_image_bytes(&bytes, "image/png", question).await?;
            resp["analysis"] = Value::String(analysis);
        }
        Ok(resp)
    }
}

async fn capture_screen_png(
    path: &Path,
    crop: Option<(i64, i64, i64, i64)>,
) -> Result<(i64, i64), ToolError> {
    #[cfg(windows)]
    {
        let script = format!(
            "{WIN_DPI_PREAMBLE}\n{}",
            r#"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$x = if ($env:DIAS_CX) { [int]$env:DIAS_CX } else { $bounds.X }
$y = if ($env:DIAS_CY) { [int]$env:DIAS_CY } else { $bounds.Y }
$w = if ($env:DIAS_CW) { [int]$env:DIAS_CW } else { $bounds.Width }
$h = if ($env:DIAS_CH) { [int]$env:DIAS_CH } else { $bounds.Height }
$bmp = New-Object System.Drawing.Bitmap($w, $h)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($x, $y, 0, 0, $bmp.Size)
$bmp.Save($env:DIAS_OUT, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose()
$bmp.Dispose()
Write-Output "$w,$h"
"#
        );
        let path_s = path.to_string_lossy().to_string();
        let (cx, cy, cw, ch) = match crop {
            Some((x, y, w, h)) => (x.to_string(), y.to_string(), w.to_string(), h.to_string()),
            None => (String::new(), String::new(), String::new(), String::new()),
        };
        let raw = run_powershell(
            &script,
            &[
                ("DIAS_OUT", &path_s),
                ("DIAS_CX", &cx),
                ("DIAS_CY", &cy),
                ("DIAS_CW", &cw),
                ("DIAS_CH", &ch),
            ],
        )
        .await?;
        let mut it = raw.split(',');
        let w = it
            .next()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        let h = it
            .next()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        Ok((w, h))
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("screencapture");
        cmd.arg("-x");
        if let Some((x, y, w, h)) = crop {
            cmd.arg("-R").arg(format!("{x},{y},{w},{h}"));
        }
        cmd.arg(path);
        let st = tokio::time::timeout(Duration::from_secs(HELPER_TIMEOUT_SECS), cmd.status())
            .await
            .map_err(|_| ToolError::Timeout(HELPER_TIMEOUT_SECS))??;
        if !st.success() {
            return Err(ToolError::Other(format!("screencapture exited with {st}")));
        }
        Ok((crop.map(|c| c.2).unwrap_or(0), crop.map(|c| c.3).unwrap_or(0)))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = crop;
        let st = Command::new("scrot").arg(path).status().await?;
        if !st.success() {
            return Err(ToolError::Other(format!("scrot exited with {st}")));
        }
        Ok((0, 0))
    }
}

/// One streamed desktop frame (JPEG bytes shared, never copied per viewer).
#[derive(Clone)]
pub struct DesktopFrame {
    pub seq: u64,
    pub ts_ms: u64,
    pub width: u32,
    pub height: u32,
    pub jpeg: bytes::Bytes,
}

use tokio::sync::watch;

// One frame, not a queue: a slow viewer skips directly to the current desktop.
static STREAM: Mutex<Option<watch::Sender<Option<DesktopFrame>>>> = Mutex::new(None);
static STREAM_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// Continuous native screen stream, Skydive-style: one long-lived
/// capture process (ffmpeg x11grab / gdigrab / avfoundation) emits
/// an MJPEG video stream; frames are parsed off the pipe and
/// broadcast as they arrive. No screenshot polling anywhere in
/// this path — if the capture process cannot start, the stream
/// reports the error instead of silently degrading to snapshots.
fn stream_capture_command() -> std::io::Result<Command> {
    let binary = dias_video::discover_ffmpeg().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "Set DIAS_FFMPEG_BIN to the ffmpeg executable")
    })?;
    let mut cmd = Command::new(binary);
    hide_console_window(&mut cmd);
    cmd.args(["-hide_banner", "-loglevel", "error", "-fflags", "nobuffer", "-flags", "low_delay", "-probesize", "32", "-analyzeduration", "0"]);
    #[cfg(windows)]
    cmd.args(["-f", "gdigrab", "-framerate", "30", "-i", "desktop"]);
    #[cfg(target_os = "macos")]
    cmd.args([
        "-f",
        "avfoundation",
        "-framerate",
        "30",
        "-capture_cursor",
        "1",
        "-i",
        "1:none",
    ]);
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
        cmd.args(["-f", "x11grab", "-framerate", "30", "-i", &display]);
    }
    cmd.args([
        "-vf",
        "scale='min(1920,iw)':-2",
        "-f",
        "mjpeg",
        "-q:v",
        "5",
        "-flush_packets",
        "1",
        "pipe:1",
    ]);
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    Ok(cmd)
}

/// Search only newly appended bytes plus the previous marker boundary.
fn next_jpeg(buf: &mut bytes::BytesMut, scanned: &mut usize) -> Option<bytes::Bytes> {
    use bytes::Buf;
    static END: OnceLock<aho_corasick::AhoCorasick> = OnceLock::new();
    let end = END.get_or_init(|| aho_corasick::AhoCorasick::new([b"\xff\xd9"]).unwrap());
    if *scanned == 0 {
        let Some(start) = buf.windows(2).position(|w| w == [0xff, 0xd8]) else {
            buf.advance(buf.len() - usize::from(buf.last() == Some(&0xff)));
            return None;
        };
        buf.advance(start);
    }
    let from = scanned.saturating_sub(1).max(2);
    if let Some(marker) = end.find(&buf[from..]) {
        *scanned = 0;
        return Some(buf.split_to(from + marker.end()).freeze());
    }
    *scanned = buf.len();
    None
}

/// Width/height from a JPEG SOF0/SOF2 segment.
fn jpeg_dimensions(data: &[u8]) -> (u32, u32) {
    let mut i = 2usize;
    while i + 9 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        if marker == 0xC0 || marker == 0xC2 {
            let h = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let w = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            return (w, h);
        }
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        i += 2 + len;
    }
    (0, 0)
}

pub fn subscribe_desktop_stream() -> watch::Receiver<Option<DesktopFrame>> {
    let mut stream = STREAM.lock().unwrap();
    if let Some(tx) = stream.as_ref() {
        let mut rx = tx.subscribe();
        rx.mark_changed();
        return rx;
    }
    let (tx, rx) = watch::channel(None);
    *stream = Some(tx.clone());
    tokio::spawn(async move {
        let capture = capture_frames(&tx);
        tokio::pin!(capture);
        loop {
            tokio::select! {
                _ = &mut capture => unreachable!(),
                _ = tx.closed() => {
                    // A new viewer may have joined while closed() was waking up.
                    let mut stream = STREAM.lock().unwrap();
                    if tx.receiver_count() == 0 {
                        *stream = None;
                        return; // dropping the capture future kills ffmpeg
                    }
                }
            }
        }
    });
    rx
}

async fn capture_frames(tx: &watch::Sender<Option<DesktopFrame>>) {
    use tokio::io::AsyncReadExt;
    let mut seq = 0;
    let mut last_sent = std::time::Instant::now();
    loop {
        let mut child = match stream_capture_command().and_then(|mut cmd| cmd.spawn()) {
            Ok(child) => child,
            Err(e) => {
                *STREAM_ERROR.lock().unwrap() = Some(format!("screen stream unavailable (ffmpeg): {e}"));
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        *STREAM_ERROR.lock().unwrap() = None;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut buf = bytes::BytesMut::with_capacity(256 << 10);
        let mut scanned = 0;
        loop {
            buf.reserve(65536);
            match tokio::time::timeout(Duration::from_secs(5), stdout.read_buf(&mut buf)).await {
                Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                Ok(Ok(_)) => {}
            }
            while let Some(jpeg) = next_jpeg(&mut buf, &mut scanned) {
                if last_sent.elapsed() < Duration::from_secs(1)
                    && tx.borrow().as_ref().is_some_and(|prev| prev.jpeg == jpeg)
                {
                    continue;
                }
                last_sent = std::time::Instant::now();
                seq += 1;
                let (width, height) = jpeg_dimensions(&jpeg);
                tx.send_replace(Some(DesktopFrame {
                    seq, ts_ms: now_epoch_millis() as u64, width, height, jpeg,
                }));
            }
            if buf.len() > 8 << 20 {
                buf.clear();
                scanned = 0;
            }
        }
        let _ = child.kill().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

pub fn desktop_stream_error() -> Option<String> {
    STREAM_ERROR.lock().unwrap().clone()
}

pub fn latest_desktop_frame() -> Option<DesktopFrame> {
    STREAM.lock().unwrap().as_ref()?.borrow().clone()
}

// Observe an existing stream only; headless actions never start a capture.
pub(super) async fn screen_changed(frame_before: Option<DesktopFrame>) -> bool {
    let Some(before) = frame_before else { return false };
    let Some(mut frames) = STREAM.lock().unwrap().as_ref().map(watch::Sender::subscribe) else {
        return false;
    };
    let changed = frames.wait_for(|latest| latest.as_ref().is_some_and(|after| {
        after.seq > before.seq && after.jpeg != before.jpeg
    }));
    tokio::time::timeout(Duration::from_millis(350), changed)
        .await
        .is_ok_and(|result| result.is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "captures the real desktop with ffmpeg"]
    async fn skydive_live_stream_reconnects_and_shuts_down() {
        for _ in 0..4 {
            let mut rx = subscribe_desktop_stream();
            tokio::time::timeout(Duration::from_secs(5), async {
                let first = rx.wait_for(Option::is_some).await.unwrap().clone().unwrap();
                assert!(first.width > 0 && first.height > 0);
                rx.wait_for(|f| f.as_ref().is_some_and(|f| f.seq > first.seq))
                    .await.unwrap();
            }).await.expect("no fresh desktop frame");
            drop(rx);
            tokio::task::yield_now().await;
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while STREAM.lock().unwrap().is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("capture still running without viewers");
        assert!(latest_desktop_frame().is_none());
    }

    #[test]
    fn jpeg_stream_frames_drain_and_dimensions() {
        let frame = |fill: u8| {
            let mut f = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 4, 0x38, 7, 0x80];
            f.extend([fill; 8]);
            f.extend([0xFF, 0xD9]);
            f
        };
        let mut all = frame(1);
        all.extend(frame(2));
        all.extend([0xff, 0xd8, 0x00]);
        for chunk in 1..=all.len() {
            let mut buf = bytes::BytesMut::from(&[0, 0xff][..]);
            let mut scanned = 0;
            let mut frames = Vec::new();
            for bytes in all.chunks(chunk) {
                buf.extend_from_slice(bytes);
                while let Some(jpeg) = next_jpeg(&mut buf, &mut scanned) {
                    frames.push(jpeg);
                }
            }
            assert_eq!(frames, [frame(1), frame(2)]);
            assert_eq!(buf[..], [0xff, 0xd8, 0x00]);
            assert_eq!(jpeg_dimensions(&frames[0]), (1920, 1080));
        }
    }
}
