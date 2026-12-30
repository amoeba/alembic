//! Draws a spinning cube, a crosshair at the mouse, marks where it was clicked, and a panel
//! of text, with Direct3D 9 as the game does.

use std::ffi::c_void;
use std::io::Write as _;
use std::time::Instant;

use anyhow::{Context, Result};
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Direct3D9::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{WM_LBUTTONDOWN, WM_RBUTTONDOWN};
use windows::core::{BOOL, HRESULT};
use windows_numerics::Matrix4x4;

use crate::window::{Click, Input};

/// Size of the panel, in pixels. Powers of two suit every graphics card.
const PANEL: (u32, u32) = (512, 256);
/// How much of its height is shown while idle, without the latest input. Otherwise it would
/// hide most of the cube in a launcher's small picture.
const IDLE_PANEL: f32 = 0.5;
const BACKGROUND: u32 = 0xff20_2838;
const CROSSHAIR: u32 = 0xffff_ff00;
/// `D3DTS_WORLDMATRIX(0)`, which is a macro.
const WORLD: D3DTRANSFORMSTATETYPE = D3DTRANSFORMSTATETYPE(256);

const D3DERR_DEVICELOST: HRESULT = HRESULT(0x8876_0868_u32 as i32);

/// A corner of the cube.
#[repr(C)]
#[derive(Clone, Copy)]
struct Corner {
    position: [f32; 3],
    color: u32,
}
const CORNER: u32 = D3DFVF_XYZ | D3DFVF_DIFFUSE;

/// A point in window coordinates.
#[repr(C)]
#[derive(Clone, Copy)]
struct Pixel {
    /// The last two are depth and 1/w.
    position: [f32; 4],
    color: u32,
    texture: [f32; 2],
}
const PIXEL: u32 = D3DFVF_XYZRHW | D3DFVF_DIFFUSE | D3DFVF_TEX1;

fn pixel(x: f32, y: f32, color: u32, texture: [f32; 2]) -> Pixel {
    Pixel {
        position: [x, y, 0.0, 1.0],
        color,
        texture,
    }
}

/// The lines that mark a click: a square where the button went down, and a line from there
/// to where it came up.
fn mark(click: &Click) -> Vec<Pixel> {
    const SIZE: f32 = 6.0;
    let color = match click.message {
        WM_LBUTTONDOWN => 0xff60_ff60,
        WM_RBUTTONDOWN => 0xffff_6060,
        _ => 0xff60_c0ff,
    };
    let at = |(x, y): (i32, i32)| (x as f32, y as f32);
    let (x, y) = at(click.down);
    let (left, top, right, bottom) = (x - SIZE, y - SIZE, x + SIZE, y + SIZE);
    let (to_x, to_y) = at(click.up.unwrap_or(click.down));
    let points = [
        (left, top),
        (right, top),
        (right, top),
        (right, bottom),
        (right, bottom),
        (left, bottom),
        (left, bottom),
        (left, top),
        (x, y),
        (to_x, to_y),
    ];
    points.map(|(x, y)| pixel(x, y, color, [0.0; 2])).into()
}

pub struct Renderer {
    window: HWND,
    device: IDirect3DDevice9,
    adapter: String,
    /// Size of the back buffer.
    size: (u32, u32),
    /// Whether the device has to be reset before drawing again.
    lost: bool,
    panel: IDirect3DTexture9,
    text: TextBitmap,
    cube: [Corner; 36],
    started: Instant,
    frames: u32,
    /// When we last worked out the frame rate, and the frames drawn by then.
    counted: (Instant, u32),
    fps: f32,
    log_fps: bool,
}

impl Renderer {
    pub fn new(window: HWND, log_fps: bool) -> Result<Self> {
        let size = (1, 1);
        let (device, adapter, panel) = unsafe {
            let d3d = Direct3DCreate9(D3D_SDK_VERSION).context("No Direct3D 9")?;
            let mut adapter = D3DADAPTER_IDENTIFIER9::default();
            d3d.GetAdapterIdentifier(D3DADAPTER_DEFAULT, 0, &mut adapter)?;
            let description = adapter.Description;
            let adapter = description.iter().take_while(|c| **c != 0);
            let adapter = adapter.map(|c| char::from(*c as u8)).collect();

            let mut device = None;
            d3d.CreateDevice(
                D3DADAPTER_DEFAULT,
                D3DDEVTYPE_HAL,
                window,
                D3DCREATE_HARDWARE_VERTEXPROCESSING as u32,
                &mut parameters(window, size),
                &mut device,
            )
            .context("Failed to create a Direct3D 9 device")?;
            let device = device.context("No Direct3D 9 device")?;

            let mut panel = None;
            // Managed textures survive the device being reset.
            device.CreateTexture(
                PANEL.0,
                PANEL.1,
                1,
                0,
                D3DFMT_X8R8G8B8,
                D3DPOOL_MANAGED,
                &mut panel,
                std::ptr::null_mut(),
            )?;
            (device, adapter, panel.context("No texture")?)
        };
        let now = Instant::now();
        Ok(Self {
            window,
            device,
            adapter,
            size,
            lost: false,
            panel,
            text: TextBitmap::new()?,
            cube: cube(),
            started: now,
            frames: 0,
            counted: (now, 0),
            fps: 0.0,
            log_fps,
        })
    }

    pub fn draw(&mut self, title: &str, size: (u32, u32), input: &Input) -> Result<()> {
        if size.0 == 0 || size.1 == 0 || !self.prepare(size)? {
            return Ok(());
        }
        self.frames += 1;
        let (since, frames) = self.counted;
        let elapsed = since.elapsed().as_secs_f32();
        if elapsed >= 1.0 {
            self.fps = (self.frames - frames) as f32 / elapsed;
            self.counted = (Instant::now(), self.frames);
            if self.log_fps {
                // There may be nowhere to print to.
                let mut out = std::io::stdout();
                let _ = writeln!(out, "fps {} {:.1}", std::process::id(), self.fps);
                let _ = out.flush();
            }
        }

        let typed: String = input.typed.iter().collect();
        let recent = if input.active {
            input.recent.iter().cloned().collect::<Vec<_>>().join("\n")
        } else {
            String::new()
        };
        let text = format!(
            "{title}\n{}\n{}x{}  {:.0} fps  frame {}  {}\nMouse {},{}  wheel {}  {}\n\
             Keys {}\nTyped {typed}\n{} messages\n\n{recent}",
            self.adapter,
            size.0,
            size.1,
            self.fps,
            self.frames,
            if input.active { "active" } else { "idle" },
            input.mouse.0,
            input.mouse.1,
            input.wheel,
            input.button_names(),
            input.key_names(),
            input.messages,
        );
        self.text.draw(&text);

        unsafe {
            self.upload_text()?;
            let device = &self.device;
            let clear = (D3DCLEAR_TARGET | D3DCLEAR_ZBUFFER) as u32;
            device.Clear(0, std::ptr::null(), clear, BACKGROUND, 1.0, 0)?;
            device.BeginScene()?;
            self.draw_cube(input)?;
            self.draw_overlay(input)?;
            device.EndScene()?;
            let presented = device.Present(
                std::ptr::null(),
                std::ptr::null(),
                HWND::default(),
                std::ptr::null(),
            );
            match presented {
                Err(error) if error.code() == D3DERR_DEVICELOST => self.lost = true,
                other => other.context("Failed to present")?,
            }
        }
        Ok(())
    }

    /// Match the back buffer to the window, and get the device back if it was lost.
    /// False if it can't draw yet.
    fn prepare(&mut self, size: (u32, u32)) -> Result<bool> {
        if self.lost {
            let state = unsafe { self.device.TestCooperativeLevel() };
            if state.is_err_and(|error| error.code() == D3DERR_DEVICELOST) {
                return Ok(false);
            }
        }
        if self.lost || size != self.size {
            let reset = unsafe { self.device.Reset(&mut parameters(self.window, size)) };
            match reset {
                Err(error) if error.code() == D3DERR_DEVICELOST => {
                    self.lost = true;
                    return Ok(false);
                }
                other => other.context("Failed to reset the device")?,
            }
            self.size = size;
            self.lost = false;
        }
        Ok(true)
    }

    unsafe fn upload_text(&self) -> Result<()> {
        let mut locked = D3DLOCKED_RECT::default();
        unsafe {
            self.panel.LockRect(0, &mut locked, std::ptr::null(), 0)?;
            for (y, row) in self.text.rows().enumerate() {
                let to = locked.pBits.byte_add(y * locked.Pitch as usize);
                std::ptr::copy_nonoverlapping(row.as_ptr(), to.cast(), row.len());
            }
            self.panel.UnlockRect(0)?;
        }
        Ok(())
    }

    unsafe fn draw_cube(&self, input: &Input) -> Result<()> {
        let time = self.started.elapsed().as_secs_f32();
        let aspect = self.size.0 as f32 / self.size.1 as f32;
        let distance = (5.0 - input.wheel as f32 * 0.25).clamp(2.5, 20.0);
        let world = rotation(time * 0.8 + input.turned.0, 0.5 + input.turned.1);
        let device = &self.device;
        unsafe {
            device.SetTransform(WORLD, &world)?;
            device.SetTransform(D3DTS_VIEW, &translation(distance))?;
            device.SetTransform(D3DTS_PROJECTION, &perspective(aspect))?;
            device.SetRenderState(D3DRS_LIGHTING, 0)?;
            device.SetRenderState(D3DRS_CULLMODE, D3DCULL_NONE.0 as u32)?;
            device.SetRenderState(D3DRS_ZENABLE, 1)?;
            device.SetTexture(0, None)?;
            self.draw_points(D3DPT_TRIANGLELIST, 12, CORNER, &self.cube)
        }
    }

    unsafe fn draw_overlay(&self, input: &Input) -> Result<()> {
        let device = &self.device;
        let (width, height) = (PANEL.0 as f32, PANEL.1 as f32);
        // Direct3D 9 puts the middle of a pixel, not its corner, at whole numbers.
        let corner = |u: f32, v: f32| {
            let (x, y) = (8.0 + u * width - 0.5, 8.0 + v * height - 0.5);
            pixel(x, y, CROSSHAIR, [u, v])
        };
        let bottom = if input.active { 1.0 } else { IDLE_PANEL };
        let panel = [(0.0, 0.0), (1.0, 0.0), (0.0, bottom), (1.0, bottom)];
        let panel = panel.map(|(u, v)| corner(u, v));

        let (x, y) = (input.mouse.0 as f32, input.mouse.1 as f32);
        let line = |x: f32, y: f32| pixel(x, y, CROSSHAIR, [0.0; 2]);
        let mut lines: Vec<Pixel> = input.clicks.iter().flat_map(mark).collect();
        lines.extend([
            line(x - 12.0, y),
            line(x + 13.0, y),
            line(x, y - 12.0),
            line(x, y + 13.0),
        ]);
        unsafe {
            device.SetRenderState(D3DRS_ZENABLE, 0)?;
            device.SetTexture(0, &self.panel)?;
            device.SetTextureStageState(0, D3DTSS_COLOROP, D3DTOP_SELECTARG1.0 as u32)?;
            device.SetTextureStageState(0, D3DTSS_COLORARG1, D3DTA_TEXTURE)?;
            self.draw_points(D3DPT_TRIANGLESTRIP, 2, PIXEL, &panel)?;
            device.SetTexture(0, None)?;
            device.SetTextureStageState(0, D3DTSS_COLORARG1, D3DTA_DIFFUSE)?;
            self.draw_points(D3DPT_LINELIST, lines.len() as u32 / 2, PIXEL, &lines)
        }
    }

    /// `format` has to describe `T`, and `points` be enough for `count` shapes.
    unsafe fn draw_points<T>(
        &self,
        shape: D3DPRIMITIVETYPE,
        count: u32,
        format: u32,
        points: &[T],
    ) -> Result<()> {
        unsafe {
            self.device.SetFVF(format)?;
            self.device.DrawPrimitiveUP(
                shape,
                count,
                points.as_ptr().cast(),
                size_of::<T>() as u32,
            )?;
        }
        Ok(())
    }
}

fn parameters(window: HWND, size: (u32, u32)) -> D3DPRESENT_PARAMETERS {
    D3DPRESENT_PARAMETERS {
        BackBufferWidth: size.0,
        BackBufferHeight: size.1,
        BackBufferFormat: D3DFMT_X8R8G8B8,
        BackBufferCount: 1,
        SwapEffect: D3DSWAPEFFECT_DISCARD,
        hDeviceWindow: window,
        Windowed: BOOL(1),
        EnableAutoDepthStencil: BOOL(1),
        AutoDepthStencilFormat: D3DFMT_D24S8,
        // The window's loop sets the pace, so that the frame rate is what was asked for.
        PresentationInterval: D3DPRESENT_INTERVAL_IMMEDIATE as u32,
        ..Default::default()
    }
}

/// Two triangles for each face, each face in its own color.
fn cube() -> [Corner; 36] {
    const COLORS: [u32; 6] = [
        0xffe0_5050,
        0xff50_c060,
        0xff50_80e0,
        0xffe0_c040,
        0xffb0_60d0,
        0xff40_c0c8,
    ];
    const FACE: [(f32, f32); 6] = [
        (-1.0, -1.0),
        (1.0, -1.0),
        (1.0, 1.0),
        (-1.0, -1.0),
        (1.0, 1.0),
        (-1.0, 1.0),
    ];
    std::array::from_fn(|i| {
        let (face, (a, b)) = (i / 6, FACE[i % 6]);
        let axis = face / 2;
        let mut position = [0.0; 3];
        position[axis] = if face % 2 == 0 { 1.0 } else { -1.0 };
        position[(axis + 1) % 3] = a;
        position[(axis + 2) % 3] = b;
        Corner {
            position,
            color: COLORS[face],
        }
    })
}

// Matrices for row vectors, as Direct3D has them, with z going into the screen.

fn matrix(rows: [[f32; 4]; 4]) -> Matrix4x4 {
    // The same 16 numbers, in the same order.
    unsafe { std::mem::transmute(rows) }
}

/// Around the vertical axis, then the horizontal one.
fn rotation(yaw: f32, pitch: f32) -> Matrix4x4 {
    let ((sy, cy), (sp, cp)) = (yaw.sin_cos(), pitch.sin_cos());
    matrix([
        [cy, sy * sp, -sy * cp, 0.0],
        [0.0, cp, sp, 0.0],
        [sy, -cy * sp, cy * cp, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ])
}

fn translation(z: f32) -> Matrix4x4 {
    matrix([
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, z, 1.0],
    ])
}

/// With a 60 degree field of view.
fn perspective(aspect: f32) -> Matrix4x4 {
    let (near, far) = (0.1, 100.0);
    let scale = 1.0 / 30f32.to_radians().tan();
    let depth = far / (far - near);
    matrix([
        [scale / aspect, 0.0, 0.0, 0.0],
        [0.0, scale, 0.0, 0.0],
        [0.0, 0.0, depth, 1.0],
        [0.0, 0.0, -near * depth, 0.0],
    ])
}

/// A bitmap the size of the panel that Windows can write text to. It's never freed, since
/// there's one until we exit.
struct TextBitmap {
    context: HDC,
    pixels: *mut c_void,
}

impl TextBitmap {
    fn new() -> Result<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: PANEL.0 as i32,
                // Negative for top to bottom.
                biHeight: -(PANEL.1 as i32),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        unsafe {
            let context = CreateCompatibleDC(None);
            let bitmap =
                CreateDIBSection(Some(context), &info, DIB_RGB_COLORS, &mut pixels, None, 0)?;
            SelectObject(context, bitmap.into());
            SelectObject(context, GetStockObject(ANSI_FIXED_FONT));
            SetTextColor(context, COLORREF(0x00ff_ffff));
            SetBkMode(context, TRANSPARENT);
            Ok(Self { context, pixels })
        }
    }

    fn draw(&mut self, text: &str) {
        let mut text: Vec<u16> = text.encode_utf16().collect();
        let mut rect = RECT {
            right: PANEL.0 as i32,
            bottom: PANEL.1 as i32,
            ..Default::default()
        };
        unsafe {
            FillRect(self.context, &rect, HBRUSH(GetStockObject(BLACK_BRUSH).0));
            (rect.left, rect.top) = (8, 6);
            DrawTextW(self.context, &mut text, &mut rect, DT_NOPREFIX);
            // GDI may put drawing off until it's asked not to.
            let _ = GdiFlush();
        }
    }

    fn rows(&self) -> impl Iterator<Item = &[u32]> {
        let length = (PANEL.0 * PANEL.1) as usize;
        // It's 32 bits a pixel, so there's no padding.
        let pixels = unsafe { std::slice::from_raw_parts(self.pixels.cast::<u32>(), length) };
        pixels
            .as_chunks::<{ PANEL.0 as usize }>()
            .0
            .iter()
            .map(|row| row.as_slice())
    }
}
