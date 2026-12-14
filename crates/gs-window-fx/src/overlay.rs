//! Hardware-accelerated Direct3D11 + DirectComposition overlay for Genie warp & Close fade.
//!
//! Draws a textured triangle mesh on a click-through, non-activating, topmost transparent
//! window (`WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`)
//! synced to display VSync (`Present(1, 0)` -> 60 / 120 / 240 fps depending on monitor).
//!
//! Runs on a short-lived worker thread so it NEVER blocks or delays the UI thread or
//! the target window's real minimize/close.

use std::ffi::c_void;
use std::time::Instant;

use gs_anim::{MotionPolicy, MotionPreset};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_VERTEX_BUFFER, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA,
    D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_INPUT_ELEMENT_DESC, D3D11_INPUT_PER_VERTEX_DATA, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC,
    D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT, D3D11CreateDevice, ID3D11Buffer,
    ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D,
};
use windows::Win32::Graphics::DirectComposition::{DCompositionCreateDevice, IDCompositionDevice};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R32_FLOAT,
    DXGI_FORMAT_R32G32_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_TOPMOST, MSG,
    PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SetWindowPos, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
    WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows_core::{Interface, PCSTR, w};

use crate::capture::CapturedBitmap;
use crate::genie::{FxRect, GenieVertex, build_genie_mesh, build_scale_fade_quad};

const GENIE_ROWS: usize = 24;
const GENIE_COLS: usize = 6;
const MAX_VERTS: usize = GENIE_ROWS * GENIE_COLS * 6;

const SHADER_SRC: &str = r#"
Texture2D tex0 : register(t0);
SamplerState samp0 : register(s0);

struct VSIn {
    float2 pos : POSITION;
    float2 uv  : TEXCOORD0;
    float  a   : COLOR0;
};

struct PSIn {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
    float  a   : COLOR0;
};

PSIn vs_main(VSIn v) {
    PSIn o;
    o.pos = float4(v.pos, 0.0, 1.0);
    o.uv  = v.uv;
    o.a   = v.a;
    return o;
}

float4 ps_main(PSIn p) : SV_TARGET {
    float4 c = tex0.Sample(samp0, p.uv);
    float a = c.a * p.a;
    // Output premultiplied BGRA for DirectComposition swap chain.
    return float4(c.rgb * a, a);
}
"#;

/// Telemetry returned after an overlay animation completes (used by the spike benchmark).
#[derive(Clone, Copy, Debug)]
pub struct OverlayStats {
    pub frames: u32,
    pub elapsed_ms: f32,
    pub fps: f32,
}

/// Plays a GPU-accelerated Genie minimize (`reverse = false`) or restore (`reverse = true`)
/// animation from `bmp.rect` into `dock_icon_rect`.
/// Returns `Ok(OverlayStats)` on success, or `Err(reason)` so callers can fall back silently.
pub fn play_genie_animation(
    bmp: &CapturedBitmap,
    dock_icon_rect: FxRect,
    reverse: bool,
    policy: MotionPolicy,
) -> Result<OverlayStats, String> {
    if policy.reduced {
        return Ok(OverlayStats {
            frames: 0,
            elapsed_ms: 0.0,
            fps: 0.0,
        });
    }
    let duration_ms = (380.0 / policy.speed.clamp(0.5, 2.0)).clamp(120.0, 900.0);

    // Union bounding box covering both the source window and the target dock icon.
    let pad = 12.0;
    let ov_left = bmp.rect.left.min(dock_icon_rect.left) - pad;
    let ov_top = bmp.rect.top.min(dock_icon_rect.top) - pad;
    let ov_right = bmp.rect.right.max(dock_icon_rect.right) + pad;
    let ov_bottom = bmp.rect.bottom.max(dock_icon_rect.bottom) + pad;
    let ov_w = ((ov_right - ov_left).ceil() as u32).clamp(32, 8192);
    let ov_h = ((ov_bottom - ov_top).ceil() as u32).clamp(32, 8192);

    let src_local = FxRect::new(
        bmp.rect.left - ov_left,
        bmp.rect.top - ov_top,
        bmp.rect.right - ov_left,
        bmp.rect.bottom - ov_top,
    );
    let dst_local = FxRect::new(
        dock_icon_rect.left - ov_left,
        dock_icon_rect.top - ov_top,
        dock_icon_rect.right - ov_left,
        dock_icon_rect.bottom - ov_top,
    );

    run_d3d_overlay(
        ov_left.round() as i32,
        ov_top.round() as i32,
        ov_w,
        ov_h,
        bmp,
        duration_ms,
        |u| {
            let progress = if reverse { 1.0 - u } else { u };
            build_genie_mesh(src_local, dst_local, progress, GENIE_ROWS, GENIE_COLS)
        },
    )
}

/// Plays a macOS-style scale-down + fade-out animation (Task 4 close animation & Genie fallback).
pub fn play_scale_fade_animation(
    bmp: &CapturedBitmap,
    policy: MotionPolicy,
) -> Result<OverlayStats, String> {
    if policy.reduced {
        return Ok(OverlayStats {
            frames: 0,
            elapsed_ms: 0.0,
            fps: 0.0,
        });
    }
    let spec = policy.resolve(MotionPreset::Snappy);
    let duration_ms = (spec.duration_ms * 0.9).clamp(90.0, 500.0);

    let pad = 8.0;
    let ov_left = bmp.rect.left - pad;
    let ov_top = bmp.rect.top - pad;
    let ov_w = ((bmp.rect.width() + pad * 2.0).ceil() as u32).clamp(32, 8192);
    let ov_h = ((bmp.rect.height() + pad * 2.0).ceil() as u32).clamp(32, 8192);
    let src_local = FxRect::new(
        pad,
        pad,
        pad + bmp.rect.width(),
        pad + bmp.rect.height(),
    );

    run_d3d_overlay(
        ov_left.round() as i32,
        ov_top.round() as i32,
        ov_w,
        ov_h,
        bmp,
        duration_ms,
        |u| {
            let ease = 1.0 - (1.0 - u).powi(3);
            let scale = 1.0 - 0.08 * ease; // subtle macOS 1.0 -> 0.92 scale-down
            let alpha = 1.0 - ease;
            build_scale_fade_quad(src_local, scale, alpha).to_vec()
        },
    )
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn run_d3d_overlay(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    bmp: &CapturedBitmap,
    duration_ms: f32,
    mut build_verts: impl FnMut(f32) -> Vec<GenieVertex>,
) -> Result<OverlayStats, String> {
    unsafe {
        let class_name = w!("GlassShellWindowFxOverlay");
        let hinst = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let ex = WINDOW_EX_STYLE(
            WS_EX_TOPMOST.0
                | WS_EX_TOOLWINDOW.0
                | WS_EX_NOACTIVATE.0
                | WS_EX_TRANSPARENT.0
                | WS_EX_NOREDIRECTIONBITMAP.0,
        );
        let hwnd = CreateWindowExW(
            ex,
            class_name,
            w!("GlassShell FX"),
            WINDOW_STYLE(WS_POPUP.0),
            x,
            y,
            w as i32,
            h as i32,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))?;

        let result = run_d3d_loop(hwnd, w, h, bmp, duration_ms, &mut build_verts);
        let _ = DestroyWindow(hwnd);
        result
    }
}

unsafe fn run_d3d_loop(
    hwnd: HWND,
    w: u32,
    h: u32,
    bmp: &CapturedBitmap,
    duration_ms: f32,
    build_verts: &mut dyn FnMut(f32) -> Vec<GenieVertex>,
) -> Result<OverlayStats, String> {
    unsafe {
        // 1. Create D3D11 hardware device.
        let mut device: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        let feature_levels = [D3D_FEATURE_LEVEL_11_0];
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )
        .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
        let device = device.ok_or("no D3D11 device")?;
        let ctx = ctx.ok_or("no D3D11 context")?;

        let dxgi_dev: IDXGIDevice = device.cast().map_err(|e| format!("IDXGIDevice: {e}"))?;
        let adapter = dxgi_dev.GetAdapter().map_err(|e| format!("GetAdapter: {e}"))?;
        let factory: IDXGIFactory2 = adapter
            .GetParent()
            .map_err(|e| format!("IDXGIFactory2: {e}"))?;

        // 2. Create premultiplied-alpha composition swap chain + bind to DirectComposition.
        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        let swapchain = factory
            .CreateSwapChainForComposition(&device, &sc_desc, None)
            .map_err(|e| format!("CreateSwapChainForComposition: {e}"))?;

        let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_dev)
            .map_err(|e| format!("DCompositionCreateDevice: {e}"))?;
        let target = dcomp
            .CreateTargetForHwnd(hwnd, true)
            .map_err(|e| format!("CreateTargetForHwnd: {e}"))?;
        let visual = dcomp
            .CreateVisual()
            .map_err(|e| format!("CreateVisual: {e}"))?;
        visual
            .SetContent(&swapchain)
            .map_err(|e| format!("SetContent: {e}"))?;
        target
            .SetRoot(&visual)
            .map_err(|e| format!("SetRoot: {e}"))?;
        dcomp.Commit().map_err(|e| format!("Commit: {e}"))?;

        let backbuf: ID3D11Texture2D = swapchain
            .GetBuffer(0)
            .map_err(|e| format!("GetBuffer: {e}"))?;
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        device
            .CreateRenderTargetView(&backbuf, None, Some(&mut rtv))
            .map_err(|e| format!("CreateRenderTargetView: {e}"))?;
        let rtv = rtv.ok_or("no RTV")?;

        // 3. Compile tiny inline VS/PS shaders.
        let vs_blob = compile_shader(SHADER_SRC, "vs_main\0", "vs_5_0\0")?;
        let ps_blob = compile_shader(SHADER_SRC, "ps_main\0", "ps_5_0\0")?;
        let mut vs = None;
        device
            .CreateVertexShader(&vs_blob, None, Some(&mut vs))
            .map_err(|e| format!("CreateVertexShader: {e}"))?;
        let vs = vs.ok_or("no VS")?;
        let mut ps = None;
        device
            .CreatePixelShader(&ps_blob, None, Some(&mut ps))
            .map_err(|e| format!("CreatePixelShader: {e}"))?;
        let ps = ps.ok_or("no PS")?;

        let layout_desc = [
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"POSITION\0".as_ptr()),
                Format: DXGI_FORMAT_R32G32_FLOAT,
                AlignedByteOffset: 0,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                ..Default::default()
            },
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"TEXCOORD\0".as_ptr()),
                Format: DXGI_FORMAT_R32G32_FLOAT,
                AlignedByteOffset: 8,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                ..Default::default()
            },
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"COLOR\0".as_ptr()),
                Format: DXGI_FORMAT_R32_FLOAT,
                AlignedByteOffset: 16,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                ..Default::default()
            },
        ];
        let mut input_layout = None;
        device
            .CreateInputLayout(&layout_desc, &vs_blob, Some(&mut input_layout))
            .map_err(|e| format!("CreateInputLayout: {e}"))?;
        let input_layout = input_layout.ok_or("no input layout")?;

        // 4. Upload captured window BGRA texture.
        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: bmp.width,
            Height: bmp.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let init_data = D3D11_SUBRESOURCE_DATA {
            pSysMem: bmp.bgra.as_ptr() as *const c_void,
            SysMemPitch: bmp.width * 4,
            ..Default::default()
        };
        let mut tex = None;
        device
            .CreateTexture2D(&tex_desc, Some(&init_data), Some(&mut tex))
            .map_err(|e| format!("CreateTexture2D: {e}"))?;
        let tex = tex.ok_or("no texture")?;
        let mut srv = None;
        device
            .CreateShaderResourceView(&tex, None, Some(&mut srv))
            .map_err(|e| format!("CreateSRV: {e}"))?;
        let srv = srv.ok_or("no SRV")?;

        let samp_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ..Default::default()
        };
        let mut sampler = None;
        device
            .CreateSamplerState(&samp_desc, Some(&mut sampler))
            .map_err(|e| format!("CreateSamplerState: {e}"))?;
        let sampler = sampler.ok_or("no sampler")?;

        let mut blend_desc = D3D11_BLEND_DESC::default();
        blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut blend_state = None;
        device
            .CreateBlendState(&blend_desc, Some(&mut blend_state))
            .map_err(|e| format!("CreateBlendState: {e}"))?;

        // 5. Dynamic vertex buffer.
        let vb_desc = D3D11_BUFFER_DESC {
            ByteWidth: (MAX_VERTS * std::mem::size_of::<GenieVertex>()) as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let mut vb: Option<ID3D11Buffer> = None;
        device
            .CreateBuffer(&vb_desc, None, Some(&mut vb))
            .map_err(|e| format!("CreateBuffer: {e}"))?;
        let vb = vb.ok_or("no VB")?;

        let vp = D3D11_VIEWPORT {
            Width: w as f32,
            Height: h as f32,
            MaxDepth: 1.0,
            ..Default::default()
        };

        // Show overlay non-activating & topmost right before first frame.
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );

        let inv_w = 2.0 / (w as f32);
        let inv_h = 2.0 / (h as f32);
        let start = Instant::now();
        let mut frames = 0u32;

        loop {
            // Drain any pending window messages so the overlay window stays responsive.
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let elapsed_ms = start.elapsed().as_secs_f32() * 1000.0;
            let u = (elapsed_ms / duration_ms).clamp(0.0, 1.0);

            let mut verts = build_verts(u);
            let count = verts.len().min(MAX_VERTS);
            // Convert overlay pixel coordinates -> D3D NDC (-1..1, +Y up).
            for v in &mut verts[..count] {
                v.x = v.x * inv_w - 1.0;
                v.y = 1.0 - v.y * inv_h;
            }

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&vb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .map_err(|e| format!("Map VB: {e}"))?;
            std::ptr::copy_nonoverlapping(
                verts.as_ptr(),
                mapped.pData as *mut GenieVertex,
                count,
            );
            ctx.Unmap(&vb, 0);

            let clear = [0.0f32, 0.0, 0.0, 0.0];
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.ClearRenderTargetView(&rtv, &clear);
            ctx.RSSetViewports(Some(&[vp]));
            ctx.IASetInputLayout(&input_layout);
            let stride = std::mem::size_of::<GenieVertex>() as u32;
            let offset = 0u32;
            ctx.IASetVertexBuffers(0, 1, Some(&Some(vb.clone())), Some(&stride), Some(&offset));
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&vs, None);
            ctx.PSSetShader(&ps, None);
            ctx.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(sampler.clone())]));
            if let Some(bs) = blend_state.as_ref() {
                ctx.OMSetBlendState(bs, None, 0xFFFF_FFFF);
            }
            ctx.Draw(count as u32, 0);

            // VSync present (1 = monitor refresh rate: 60 / 120 / 240 Hz).
            let _ = swapchain.Present(1, DXGI_PRESENT(0));
            frames += 1;

            if u >= 1.0 {
                break;
            }
        }

        let elapsed_ms = start.elapsed().as_secs_f32() * 1000.0;
        let fps = if elapsed_ms > 0.0 {
            frames as f32 / (elapsed_ms / 1000.0)
        } else {
            0.0
        };
        Ok(OverlayStats {
            frames,
            elapsed_ms,
            fps,
        })
    }
}

unsafe fn compile_shader(src: &str, entry: &str, target: &str) -> Result<Vec<u8>, String> {
    unsafe {
        let mut blob = None;
        let mut err = None;
        let hr = D3DCompile(
            src.as_ptr() as *const c_void,
            src.len(),
            None,
            None,
            None,
            PCSTR(entry.as_ptr()),
            PCSTR(target.as_ptr()),
            0,
            0,
            &mut blob,
            Some(&mut err),
        );
        if let Err(e) = hr {
            let detail = err
                .map(|b| {
                    let s = std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize());
                    String::from_utf8_lossy(s).into_owned()
                })
                .unwrap_or_default();
            return Err(format!("D3DCompile {entry}: {e} {detail}"));
        }
        let b = blob.ok_or("no shader blob")?;
        let slice = std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize());
        Ok(slice.to_vec())
    }
}
