//! Spike #2 for the Linux port of `wall`.
//!
//! Goal: prove we can XComposite-capture an individual X11/Xwayland window's
//! pixels on this machine — especially a Wine/DirectX window (`acclient.exe`),
//! which is the flagged risk (some Wine/DXVK windows capture black). This first
//! cut reads the redirected window's backing pixmap back to the CPU via
//! GetImage and reports how much of it is non-black, saving a PNG to eyeball.
//! Zero-copy GPU import (DRI3 -> dma-buf -> Vulkan, to feed xgpui-gpu-interop)
//! is the follow-up once we know the content is actually there.
//!
//! Usage:
//!   wall-xcomposite-spike list
//!   wall-xcomposite-spike capture <name-substring|0xWINDOWID> [out.png]

use anyhow::{Context as _, Result, bail};
use x11rb::connection::Connection;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, ImageFormat, Window,
};
use x11rb::rust_connection::RustConnection;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("list");

    let (conn, screen_num) = RustConnection::connect(None).context("connect to X server")?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;

    // Composite must be present; ask for the version with RedirectWindow.
    let v = conn
        .composite_query_version(0, 4)
        .context("composite query")?
        .reply()
        .context("composite not available")?;
    eprintln!("Composite {}.{}", v.major_version, v.minor_version);

    match cmd {
        "list" => list_windows(&conn, root),
        "capture" => {
            let needle = args.get(2).context("usage: capture <name|0xid> [out.png]")?;
            let out = args.get(3).map(String::as_str).unwrap_or("capture.png");
            let win = resolve_window(&conn, root, needle)?;
            capture(&conn, win, out)
        }
        other => bail!("unknown command {other:?}; use list|capture"),
    }
}

/// Toplevel windows the WM manages, from _NET_CLIENT_LIST, with their names.
fn client_list(conn: &RustConnection, root: Window) -> Result<Vec<(Window, String)>> {
    let net_client_list = intern(conn, "_NET_CLIENT_LIST")?;
    let reply = conn
        .get_property(false, root, net_client_list, AtomEnum::WINDOW, 0, u32::MAX)?
        .reply()?;
    let mut out = Vec::new();
    if let Some(wins) = reply.value32() {
        for w in wins {
            out.push((w, window_name(conn, w).unwrap_or_default()));
        }
    }
    Ok(out)
}

fn list_windows(conn: &RustConnection, root: Window) -> Result<()> {
    let list = client_list(conn, root)?;
    if list.is_empty() {
        eprintln!("(no _NET_CLIENT_LIST windows — WM may not set it; try a raw 0xID)");
    }
    for (w, name) in list {
        let geom = conn.get_geometry(w)?.reply()?;
        println!("0x{w:08x}  {}x{}  {name}", geom.width, geom.height);
    }
    Ok(())
}

fn resolve_window(conn: &RustConnection, root: Window, needle: &str) -> Result<Window> {
    if let Some(hex) = needle.strip_prefix("0x") {
        return Ok(u32::from_str_radix(hex, 16).context("bad window id")?);
    }
    let list = client_list(conn, root)?;
    let lower = needle.to_lowercase();
    list.into_iter()
        .find(|(_, n)| n.to_lowercase().contains(&lower))
        .map(|(w, _)| w)
        .with_context(|| format!("no window whose name contains {needle:?}"))
}

fn capture(conn: &RustConnection, win: Window, out: &str) -> Result<()> {
    let geom = conn.get_geometry(win)?.reply().context("get_geometry")?;
    let (w, h) = (geom.width, geom.height);
    eprintln!(
        "window 0x{win:08x}: {w}x{h} depth {} — {}",
        geom.depth,
        window_name(conn, win).unwrap_or_default()
    );
    if w == 0 || h == 0 {
        bail!("window has zero size");
    }

    // Redirect to an off-screen backing pixmap (Automatic: keep it on screen too,
    // so we coexist with the running compositor), then name that pixmap.
    conn.composite_redirect_window(win, Redirect::AUTOMATIC)
        .context("redirect_window")?
        .check()
        .context("redirect_window failed (another manual redirect? bad window?)")?;
    let pixmap = conn.generate_id()?;
    conn.composite_name_window_pixmap(win, pixmap)
        .context("name_window_pixmap")?
        .check()
        .context("name_window_pixmap failed")?;

    // Pull the pixels back to the CPU. (Not zero-copy; this only proves the
    // content is capturable at all.)
    let img = conn
        .get_image(ImageFormat::Z_PIXMAP, pixmap, 0, 0, w, h, u32::MAX)
        .context("get_image")?
        .reply()
        .context("get_image reply (Xwayland may refuse a GL/DXVK pixmap here)")?;

    let data = img.data;
    let bpp = if geom.depth > 24 { 4 } else { 4 }; // Z_PIXMAP pads 24bpp to 32
    let expected = w as usize * h as usize * bpp;
    eprintln!("got {} bytes (expected ~{expected}), depth-reply {}", data.len(), img.depth);

    // Interpret as little-endian BGRX and measure non-black + average luma.
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    let mut nonblack = 0u64;
    let mut sum_luma = 0u64;
    let px = (data.len() / 4).min(w as usize * h as usize);
    for i in 0..px {
        let b = data[i * 4];
        let g = data[i * 4 + 1];
        let r = data[i * 4 + 2];
        rgba.extend_from_slice(&[r, g, b, 255]);
        if r > 8 || g > 8 || b > 8 {
            nonblack += 1;
        }
        sum_luma += (r as u64 * 2 + g as u64 * 3 + b as u64) / 6;
    }
    let total = px.max(1) as u64;
    eprintln!(
        "non-black pixels: {nonblack}/{total} ({:.1}%), avg luma {}",
        nonblack as f64 / total as f64 * 100.0,
        sum_luma / total
    );

    if rgba.len() == w as usize * h as usize * 4 {
        image::save_buffer(out, &rgba, w as u32, h as u32, image::ColorType::Rgba8)
            .context("save png")?;
        eprintln!("saved {out}");
    } else {
        eprintln!("size mismatch, not saving (rgba {} vs {})", rgba.len(), w as usize * h as usize * 4);
    }

    if nonblack == 0 {
        bail!("CAPTURE IS BLACK — the Wine/DXVK-black-window risk likely bit us");
    }
    Ok(())
}

fn intern(conn: &RustConnection, name: &str) -> Result<u32> {
    Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
}

fn window_name(conn: &RustConnection, win: Window) -> Result<String> {
    let net_name = intern(conn, "_NET_WM_NAME")?;
    let utf8 = intern(conn, "UTF8_STRING")?;
    let r = conn
        .get_property(false, win, net_name, utf8, 0, u32::MAX)?
        .reply()?;
    if !r.value.is_empty() {
        return Ok(String::from_utf8_lossy(&r.value).into_owned());
    }
    // Fall back to WM_NAME (latin1).
    let r = conn
        .get_property(false, win, AtomEnum::WM_NAME, AtomEnum::STRING, 0, u32::MAX)?
        .reply()?;
    Ok(String::from_utf8_lossy(&r.value).into_owned())
}
