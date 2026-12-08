//! GPU-resident D3D11 capture pipeline for Windows:
//! - Keeps the latest client-area frame on the GPU (`ID3D11Texture2D` double buffer).
//! - Detects static frames in `< 0.2 ms` via a compute shader reading back only 4 bytes.
//! - Crops and normalizes only the requested ROI (or normalized frame) directly on the GPU
//!   into reusable buffers, avoiding per-frame full-res CPU readbacks and heap allocations.
//! - Provides on-demand full-resolution CPU readback for MCP screenshot consumers.

use std::{ffi::c_void, time::Duration};

use image::RgbImage;
use windows::{
    Win32::Graphics::{
        Direct3D::D3D11_SRV_DIMENSION_TEXTURE2D,
        Direct3D11::{
            D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS,
            D3D11_BOX, D3D11_BUFFER_DESC, D3D11_BUFFER_UAV, D3D11_CPU_ACCESS_READ,
            D3D11_CPU_ACCESS_WRITE, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ,
            D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE,
            D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, D3D11_SHADER_RESOURCE_VIEW_DESC,
            D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV, D3D11_TEXTURE2D_DESC,
            D3D11_UAV_DIMENSION_BUFFER, D3D11_UNORDERED_ACCESS_VIEW_DESC,
            D3D11_UNORDERED_ACCESS_VIEW_DESC_0, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
            D3D11_USAGE_STAGING, ID3D11Buffer, ID3D11ComputeShader, ID3D11Device,
            ID3D11DeviceContext, ID3D11Multithread, ID3D11Resource, ID3D11ShaderResourceView,
            ID3D11Texture2D, ID3D11UnorderedAccessView,
        },
        Dxgi::{
            Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC},
            DXGI_ERROR_WAS_STILL_DRAWING, IDXGIDevice3,
        },
    },
    core::{Interface, Param},
};

use crate::gpu::compile_cs;

const DIFF_HLSL: &str = r"
cbuffer DiffParams : register(b0) {
    uint width;
    uint height;
    uint y_start;
    uint y_end;
};

Texture2D<unorm float4> tex_a : register(t0);
Texture2D<unorm float4> tex_b : register(t1);
RWStructuredBuffer<uint> out_diff : register(u0);

groupshared uint g_changed;
groupshared uint g_early;

[numthreads(16, 16, 1)]
void main(uint3 dtid : SV_DispatchThreadID, uint gidx : SV_GroupIndex) {
    if (gidx == 0) {
        g_changed = 0;
        g_early = out_diff[0];
    }
    GroupMemoryBarrierWithGroupSync();
    if (g_early != 0) {
        return;
    }

    uint y = y_start + dtid.y;
    uint x0 = dtid.x * 4;
    if (y < y_end && x0 < width) {
        uint x1 = min(x0 + 4, width);
        uint local_changed = 0;
        for (uint x = x0; x < x1; ++x) {
            float3 a = tex_a.Load(int3(x, y, 0)).rgb;
            float3 b = tex_b.Load(int3(x, y, 0)).rgb;
            float3 d = abs(a - b);
            if (max(d.r, max(d.g, d.b)) > 0.001) {
                local_changed = 1u;
                break;
            }
        }
        if (local_changed != 0 && g_changed == 0) {
            InterlockedOr(g_changed, 1u);
        }
    }

    GroupMemoryBarrierWithGroupSync();
    if (gidx == 0 && g_changed != 0) {
        InterlockedOr(out_diff[0], 1u);
    }
}
";

const RESIZE_ROI_HLSL: &str = r"
cbuffer RoiParams : register(b0) {
    uint src_x;
    uint src_y;
    uint src_w;
    uint src_h;
    uint dst_w;
    uint dst_h;
    uint mode; // 0 = triangle/bilinear, 1 = catmull-rom, 2 = 1:1 copy
    uint pad0;
};

Texture2D<unorm float4> src_tex : register(t0);
RWStructuredBuffer<uint> out_rgba : register(u0);

float catmull_rom(float x) {
    x = abs(x);
    if (x < 1.0) {
        return (1.5 * x - 2.5) * x * x + 1.0;
    }
    if (x < 2.0) {
        return ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0;
    }
    return 0.0;
}

uint pack_rgb(float3 c) {
    uint r = (uint)clamp(floor(c.r * 255.0 + 0.5), 0.0, 255.0);
    uint g = (uint)clamp(floor(c.g * 255.0 + 0.5), 0.0, 255.0);
    uint b = (uint)clamp(floor(c.b * 255.0 + 0.5), 0.0, 255.0);
    return r | (g << 8) | (b << 16);
}

[numthreads(16, 16, 1)]
void main(uint3 dtid : SV_DispatchThreadID) {
    if (dtid.x >= dst_w || dtid.y >= dst_h) {
        return;
    }
    if (mode == 2) {
        float3 rgb = src_tex.Load(int3(src_x + dtid.x, src_y + dtid.y, 0)).rgb;
        out_rgba[dtid.y * dst_w + dtid.x] = pack_rgb(rgb);
        return;
    }
    float sx_scale = (float)src_w / (float)dst_w;
    float sy_scale = (float)src_h / (float)dst_h;
    float cx = ((float)dtid.x + 0.5) * sx_scale - 0.5;
    float cy = ((float)dtid.y + 0.5) * sy_scale - 0.5;
    float rx = max(1.0, sx_scale);
    float ry = max(1.0, sy_scale);
    float support_x = (mode == 1) ? (2.0 * rx) : rx;
    float support_y = (mode == 1) ? (2.0 * ry) : ry;
    int x0 = max(0, (int)ceil(cx - support_x));
    int x1 = min((int)src_w - 1, (int)floor(cx + support_x));
    int y0 = max(0, (int)ceil(cy - support_y));
    int y1 = min((int)src_h - 1, (int)floor(cy + support_y));

    float3 acc = float3(0.0, 0.0, 0.0);
    float wsum = 0.0;
    for (int y = y0; y <= y1; ++y) {
        float dy = ((float)y - cy) / ry;
        float wy = (mode == 1) ? catmull_rom(dy) : max(0.0, 1.0 - abs(dy));
        if (wy == 0.0) continue;
        for (int x = x0; x <= x1; ++x) {
            float dx = ((float)x - cx) / rx;
            float wx = (mode == 1) ? catmull_rom(dx) : max(0.0, 1.0 - abs(dx));
            float w = wx * wy;
            if (w == 0.0) continue;
            float3 rgb = src_tex.Load(int3((int)src_x + x, (int)src_y + y, 0)).rgb;
            acc += rgb * w;
            wsum += w;
        }
    }
    float3 rgb = (wsum > 0.0) ? (acc / wsum) : src_tex.Load(int3((int)src_x + clamp((int)round(cx), 0, (int)src_w - 1), (int)src_y + clamp((int)round(cy), 0, (int)src_h - 1), 0)).rgb;
    out_rgba[dtid.y * dst_w + dtid.x] = pack_rgb(rgb);
}
";

const SHOP_PROBE_HLSL: &str = r"
cbuffer ProbeParams : register(b0) {
    uint x_end;
    uint y_start;
    uint y_end;
    uint stride_y;
};

Texture2D<unorm float4> src_tex : register(t0);
RWStructuredBuffer<uint> out_found : register(u0);

[numthreads(64, 1, 1)]
void main(uint3 dtid : SV_DispatchThreadID) {
    uint y = y_start + dtid.x * stride_y;
    if (y >= y_end || x_end == 0) {
        return;
    }
    uint navy_count = 0;
    for (uint x = 0; x < x_end; ++x) {
        float3 c = src_tex.Load(int3(x, y, 0)).rgb * 255.0;
        uint r = (uint)(c.r + 0.5);
        uint g = (uint)(c.g + 0.5);
        uint b = (uint)(c.b + 0.5);
        if (r < 60 && g < 85 && b >= 40 && b < 110 && b > r + 25) {
            navy_count += 1;
        }
    }
    if (navy_count * 2 >= x_end) {
        InterlockedOr(out_found[0], 1u);
    }
}
";

/// Filter mode for GPU ROI resizing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterMode {
    /// Smooth bilinear/triangle downsampling (`screen::normalize` when `w > norm_w * SMOOTH_FROM`).
    Triangle = 0,
    /// Sharp Catmull-Rom bicubic scaling (`screen::normalize` near a target width).
    CatmullRom = 1,
    /// Exact 1:1 pixel copy without resampling.
    Copy = 2,
}

/// Result of ingesting a captured D3D11 frame texture on GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ingest {
    /// Identical to the previously retained GPU frame (0 changed pixels).
    Unchanged,
    /// Differs from the previous frame (or first frame / resized client area).
    Changed { width: u32, height: u32 },
}

/// Idle capacity of the GPU ROI readback buffer (enough for the top-bar strip, ~1 MB).
const ROI_IDLE_CAP: usize = 1920 * 128;
/// Allocation granularity for growing `RoiOutput` without doubling full-frame buffers.
const ROI_GROW_STEP: usize = 16_384;
/// Number of initial `DO_NOT_WAIT` retries that yield before sleeping 1 ms.
const MAP_YIELD_ATTEMPTS: u32 = 2;
/// Maximum `DO_NOT_WAIT` poll attempts before issuing a blocking `Map` fallback.
const MAP_MAX_POLL_ATTEMPTS: u32 = 200;

/// Backoff decision taken when `ID3D11DeviceContext::Map(..., D3D11_MAP_FLAG_DO_NOT_WAIT)`
/// returns `DXGI_ERROR_WAS_STILL_DRAWING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MapPollAction {
    /// Yield briefly for sub-millisecond GPU operations (e.g. 4-byte flags).
    Yield,
    /// Sleep briefly to avoid CPU spin while waiting for larger GPU readbacks.
    Sleep(Duration),
    /// Fall back once to blocking `Map(..., 0)` so heavy GPU load never fails spuriously.
    BlockingFallback,
}

/// Pure backoff schedule for non-blocking D3D11 staging readbacks.
pub(crate) const fn map_poll_action(attempt: u32) -> MapPollAction {
    if attempt < MAP_YIELD_ATTEMPTS {
        MapPollAction::Yield
    } else if attempt < MAP_MAX_POLL_ATTEMPTS {
        MapPollAction::Sleep(Duration::from_millis(1))
    } else {
        MapPollAction::BlockingFallback
    }
}

/// Computes the exact byte-span `D3D11_BOX` for copying `pixel_count` packed `u32` pixels from
/// `roi_out.gpu` to `roi_out.staging`, avoiding full-capacity copies after buffer growth.
pub(crate) fn roi_copy_box(pixel_count: usize) -> Option<D3D11_BOX> {
    if pixel_count == 0 {
        return None;
    }
    let byte_len = u32::try_from(pixel_count.checked_mul(size_of::<u32>())?).ok()?;
    Some(D3D11_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: byte_len,
        bottom: 1,
        back: 1,
    })
}

/// Computes `(x_end, y_start, y_end, stride_y)` for `SHOP_PROBE_HLSL` on a `(width, height)` frame.
pub(crate) fn shop_probe_bounds(width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
    let u = crate::screen::unit(width, height);
    let x_end = ((0.275 * u) as u32).min(width);
    let y_start = (0.13 * u) as u32;
    let y_end = ((crate::screen::Anchor::Bottom.origin(height, u) + 0.80 * u) as u32).min(height);
    if x_end == 0 || y_start >= y_end {
        return None;
    }
    Some((x_end, y_start, y_end, 4))
}

/// Maps a CPU-readable staging resource using `D3D11_MAP_FLAG_DO_NOT_WAIT` with yield/sleep
/// backoff so staging readbacks never busy-spin a CPU core while waiting for the GPU.
///
/// Caller must ensure `flush_first` is `true` for the first map after GPU submission (or have
/// already called `ctx.Flush()`).
fn map_read_no_spin<R>(
    ctx: &ID3D11DeviceContext,
    resource: &R,
    flush_first: bool,
    label: &str,
) -> Result<D3D11_MAPPED_SUBRESOURCE, String>
where
    for<'a> &'a R: Param<ID3D11Resource>,
{
    if flush_first {
        // SAFETY: `Flush` submits queued compute/copy work so `DO_NOT_WAIT` observes completion.
        unsafe { ctx.Flush() };
    }
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    for attempt in 0..=MAP_MAX_POLL_ATTEMPTS {
        // SAFETY: `resource` is a valid CPU-readable staging resource; `mapped` outlives the call.
        let res = unsafe {
            ctx.Map(
                resource,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&raw mut mapped),
            )
        };
        match res {
            Ok(()) => return Ok(mapped),
            Err(err) if err.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                match map_poll_action(attempt) {
                    MapPollAction::Yield => std::thread::yield_now(),
                    MapPollAction::Sleep(dur) => std::thread::sleep(dur),
                    MapPollAction::BlockingFallback => {
                        // SAFETY: Single blocking fallback after exhausting non-blocking polls.
                        unsafe { ctx.Map(resource, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped)) }
                            .map_err(|e| format!("{label}: {e}"))?;
                        return Ok(mapped);
                    }
                }
            }
            Err(err) => return Err(format!("{label}: {err}")),
        }
    }
    Err(format!("{label}: exceeded non-blocking map attempts"))
}

struct RoiOutput {
    gpu: ID3D11Buffer,
    uav: ID3D11UnorderedAccessView,
    staging: ID3D11Buffer,
    capacity: usize,
}

impl RoiOutput {
    fn create(device: &ID3D11Device, cap: usize) -> Result<Self, String> {
        let cap = cap.max(1024);
        let byte_width = (cap * size_of::<u32>()) as u32;
        let gpu_desc = D3D11_BUFFER_DESC {
            ByteWidth: byte_width,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
            StructureByteStride: size_of::<u32>() as u32,
        };
        let mut gpu = None;
        // SAFETY: `gpu_desc` describes a valid UAV structured buffer.
        unsafe { device.CreateBuffer(&raw const gpu_desc, None, Some(&raw mut gpu)) }
            .map_err(|e| format!("CreateBuffer roi gpu: {e}"))?;
        let gpu = gpu.ok_or_else(|| "CreateBuffer roi gpu returned None".to_owned())?;
        let uav_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
            Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D11_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: cap as u32,
                    Flags: 0,
                },
            },
        };
        let mut uav = None;
        // SAFETY: `gpu` matches `uav_desc`.
        unsafe {
            device.CreateUnorderedAccessView(&gpu, Some(&raw const uav_desc), Some(&raw mut uav))
        }
        .map_err(|e| format!("CreateUAV roi: {e}"))?;
        let staging_desc = D3D11_BUFFER_DESC {
            ByteWidth: byte_width,
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut staging = None;
        // SAFETY: `staging_desc` describes a valid staging readback buffer.
        unsafe { device.CreateBuffer(&raw const staging_desc, None, Some(&raw mut staging)) }
            .map_err(|e| format!("CreateBuffer roi staging: {e}"))?;
        Ok(Self {
            gpu,
            uav: uav.ok_or_else(|| "CreateUAV roi returned None".to_owned())?,
            staging: staging.ok_or_else(|| "CreateBuffer roi staging returned None".to_owned())?,
            capacity: cap,
        })
    }

    fn ensure(&mut self, device: &ID3D11Device, needed: usize) -> Result<(), String> {
        if needed <= self.capacity {
            return Ok(());
        }
        let cap = needed.max(1024).next_multiple_of(ROI_GROW_STEP);
        *self = Self::create(device, cap)?;
        Ok(())
    }

    fn shrink_to_idle(&mut self, device: &ID3D11Device) -> Result<(), String> {
        if self.capacity <= ROI_IDLE_CAP * 2 {
            return Ok(());
        }
        *self = Self::create(device, ROI_IDLE_CAP)?;
        Ok(())
    }
}

struct ResidentPair {
    width: u32,
    height: u32,
    textures: [ID3D11Texture2D; 2],
    srvs: [ID3D11ShaderResourceView; 2],
    /// Index of the last texture inspected by the reader (baseline for `diff_cs` and ROI reads).
    inspected: usize,
    /// Whether `textures[inspected]` holds a valid previously inspected frame.
    has_inspected: bool,
    /// Index of a newly copied incoming texture waiting for `consume_and_diff`.
    incoming: Option<usize>,
    /// Index of the most recently captured texture (for on-demand `readback_full`).
    latest: Option<usize>,
}

/// GPU-resident D3D11 capture pipeline bound to `windows-capture`'s D3D11 device.
pub struct CapturePipeline {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    diff_cs: ID3D11ComputeShader,
    roi_cs: ID3D11ComputeShader,
    probe_cs: ID3D11ComputeShader,
    cb_16: ID3D11Buffer,
    cb_32: ID3D11Buffer,
    flag_gpu: ID3D11Buffer,
    flag_uav: ID3D11UnorderedAccessView,
    flag_staging: ID3D11Buffer,
    pair: Option<ResidentPair>,
    roi_out: RoiOutput,
}

// SAFETY: `CapturePipeline` is always accessed exclusively under a `Mutex` shared between
// the capture thread, the reader thread, and on-demand MCP screenshot callers.
unsafe impl Send for CapturePipeline {}

fn create_cbuffer(device: &ID3D11Device, byte_width: u32) -> Result<ID3D11Buffer, String> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: byte_width,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut buf = None;
    // SAFETY: `desc` has 16-byte aligned size for a dynamic constant buffer.
    unsafe { device.CreateBuffer(&raw const desc, None, Some(&raw mut buf)) }
        .map_err(|e| format!("CreateBuffer cb: {e}"))?;
    buf.ok_or_else(|| "CreateBuffer cb returned None".to_owned())
}

fn upload_cb<T: Copy>(ctx: &ID3D11DeviceContext, cb: &ID3D11Buffer, val: &T) -> Result<(), String> {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: `cb` is dynamic with `ByteWidth >= size_of::<T>()`.
    unsafe {
        ctx.Map(cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&raw mut mapped))
            .map_err(|e| format!("Map cb: {e}"))?;
        std::ptr::copy_nonoverlapping(
            std::ptr::from_ref(val).cast::<u8>(),
            mapped.pData.cast::<u8>(),
            size_of::<T>(),
        );
        ctx.Unmap(cb, 0);
    }
    Ok(())
}

fn create_resident_tex(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView), String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    // SAFETY: `desc` describes a valid GPU-only RGBA8 texture.
    unsafe { device.CreateTexture2D(&raw const desc, None, Some(&raw mut tex)) }
        .map_err(|e| format!("CreateTexture2D resident: {e}"))?;
    let tex = tex.ok_or_else(|| "CreateTexture2D resident returned None".to_owned())?;
    let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
            },
        },
    };
    let mut srv = None;
    // SAFETY: `tex` matches `srv_desc`.
    unsafe { device.CreateShaderResourceView(&tex, Some(&raw const srv_desc), Some(&raw mut srv)) }
        .map_err(|e| format!("CreateSRV resident: {e}"))?;
    let srv = srv.ok_or_else(|| "CreateSRV resident returned None".to_owned())?;
    Ok((tex, srv))
}

/// Unpacks little-endian `0x00BBGGRR` pixels from GPU readback into tightly packed RGB bytes
/// in `out_rgb`, reusing its allocation without per-byte `Vec::push` bounds checks or redundant
/// zero-filling.
pub(crate) fn unpack_packed_rgb(packed: &[u32], out_rgb: &mut Vec<u8>) {
    let byte_len = packed.len() * 3;
    if out_rgb.len() != byte_len {
        out_rgb.resize(byte_len, 0);
    }
    let (in_chunks, in_rem) = packed.as_chunks::<4>();
    let (out_chunks, out_rem) = out_rgb.as_chunks_mut::<12>();
    for (src, dst) in in_chunks.iter().zip(out_chunks.iter_mut()) {
        let [p0, p1, p2, p3] = *src;
        dst[0] = p0 as u8;
        dst[1] = (p0 >> 8) as u8;
        dst[2] = (p0 >> 16) as u8;
        dst[3] = p1 as u8;
        dst[4] = (p1 >> 8) as u8;
        dst[5] = (p1 >> 16) as u8;
        dst[6] = p2 as u8;
        dst[7] = (p2 >> 8) as u8;
        dst[8] = (p2 >> 16) as u8;
        dst[9] = p3 as u8;
        dst[10] = (p3 >> 8) as u8;
        dst[11] = (p3 >> 16) as u8;
    }
    for (&p, dst) in in_rem.iter().zip(out_rem.as_chunks_mut::<3>().0) {
        dst[0] = p as u8;
        dst[1] = (p >> 8) as u8;
        dst[2] = (p >> 16) as u8;
    }
}

impl CapturePipeline {
    /// Creates the GPU capture pipeline on the D3D11 device owning `raw_texture`.
    pub fn from_texture(raw_texture: &ID3D11Texture2D) -> Result<Self, String> {
        // SAFETY: `raw_texture` is a valid D3D11 texture; `GetDevice` and `GetImmediateContext`
        // increment COM reference counts properly.
        let (device, ctx) = unsafe {
            let device = raw_texture
                .GetDevice()
                .map_err(|e| format!("GetDevice: {e}"))?;
            let ctx = device
                .GetImmediateContext()
                .map_err(|e| format!("GetImmediateContext: {e}"))?;
            (device, ctx)
        };
        Self::new(device, ctx)
    }

    /// Creates the GPU capture pipeline on an explicit `(ID3D11Device, ID3D11DeviceContext)`.
    pub fn new(device: ID3D11Device, ctx: ID3D11DeviceContext) -> Result<Self, String> {
        let mt: ID3D11Multithread = ctx
            .cast()
            .map_err(|e| format!("QueryInterface ID3D11Multithread: {e}"))?;
        // SAFETY: Enabling D3D11 multithread protection on the immediate context serializes
        // internal WGC capture calls against reader and on-demand MCP readbacks.
        unsafe {
            let _ = mt.SetMultithreadProtected(true);
        }
        let diff_bc = compile_cs(DIFF_HLSL)?;
        let roi_bc = compile_cs(RESIZE_ROI_HLSL)?;
        let probe_bc = compile_cs(SHOP_PROBE_HLSL)?;
        let mut diff_cs = None;
        let mut roi_cs = None;
        let mut probe_cs = None;
        // SAFETY: Compiled DXBC bytecodes are valid `cs_5_0` shaders.
        unsafe {
            device
                .CreateComputeShader(&diff_bc, None, Some(&raw mut diff_cs))
                .map_err(|e| format!("CreateComputeShader diff: {e}"))?;
            device
                .CreateComputeShader(&roi_bc, None, Some(&raw mut roi_cs))
                .map_err(|e| format!("CreateComputeShader roi: {e}"))?;
            device
                .CreateComputeShader(&probe_bc, None, Some(&raw mut probe_cs))
                .map_err(|e| format!("CreateComputeShader probe: {e}"))?;
        }
        let flag_out = RoiOutput::create(&device, 1)?;
        let roi_out = RoiOutput::create(&device, ROI_IDLE_CAP)?;
        Ok(Self {
            cb_16: create_cbuffer(&device, 16)?,
            cb_32: create_cbuffer(&device, 32)?,
            diff_cs: diff_cs.ok_or_else(|| "diff_cs None".to_owned())?,
            roi_cs: roi_cs.ok_or_else(|| "roi_cs None".to_owned())?,
            probe_cs: probe_cs.ok_or_else(|| "probe_cs None".to_owned())?,
            flag_gpu: flag_out.gpu,
            flag_uav: flag_out.uav,
            flag_staging: flag_out.staging,
            pair: None,
            roi_out,
            device,
            ctx,
        })
    }

    /// Shrinks the GPU/staging ROI readback buffer back to strip size when full-frame
    /// readbacks are no longer active and flushes/trims deferred D3D11 driver allocations.
    pub fn shrink_roi(&mut self) {
        if self.roi_out.shrink_to_idle(&self.device).is_ok() {
            // SAFETY: Flushing the immediate context commits deferred buffer destruction,
            // and `IDXGIDevice3::Trim` asks the DXGI driver to release pooled scratch memory.
            unsafe {
                self.ctx.Flush();
                if let Ok(dxgi) = self.device.cast::<IDXGIDevice3>() {
                    dxgi.Trim();
                }
            }
        }
    }

    /// Whether this pipeline is bound to the same D3D11 device as `other`.
    pub fn same_device(&self, other: &ID3D11Device) -> bool {
        self.device == *other
    }

    /// Latest captured client dimensions `(width, height)`, if any frame has been copied in.
    pub fn dimensions(&self) -> Option<(u32, u32)> {
        self.pair
            .as_ref()
            .filter(|p| p.latest.is_some())
            .map(|p| (p.width, p.height))
    }

    /// Dimensions `(width, height)` of the last reader-inspected texture, if any.
    pub fn inspected_dimensions(&self) -> Option<(u32, u32)> {
        self.pair
            .as_ref()
            .filter(|p| p.has_inspected)
            .map(|p| (p.width, p.height))
    }

    /// Asynchronously copies the client rect `(left, top, w, h)` of `frame_tex` into the
    /// incoming GPU texture slot without dispatching compute shaders or calling `Map(READ)`.
    /// Intended for WGC's `on_frame_arrived` callback.
    pub fn copy_incoming(
        &mut self,
        frame_tex: &ID3D11Texture2D,
        (left, top, w, h): (u32, u32, u32, u32),
    ) -> Result<Option<(u32, u32)>, String> {
        if w == 0 || h == 0 {
            return Ok(None);
        }
        let needs_alloc = self
            .pair
            .as_ref()
            .is_none_or(|p| p.width != w || p.height != h);
        if needs_alloc {
            let (t0, s0) = create_resident_tex(&self.device, w, h)?;
            let (t1, s1) = create_resident_tex(&self.device, w, h)?;
            self.pair = Some(ResidentPair {
                width: w,
                height: h,
                textures: [t0, t1],
                srvs: [s0, s1],
                inspected: 0,
                has_inspected: false,
                incoming: None,
                latest: None,
            });
        }
        let pair = self
            .pair
            .as_mut()
            .ok_or_else(|| "resident pair missing".to_owned())?;
        let next = if pair.has_inspected {
            1 - pair.inspected
        } else {
            0
        };
        let src_box = D3D11_BOX {
            left,
            top,
            front: 0,
            right: left + w,
            bottom: top + h,
            back: 1,
        };
        // SAFETY: `src_box` lies within `frame_tex` and matches `textures[next]` dimensions `(w, h)`.
        // `Flush` submits the copy asynchronously so the GPU starts copying immediately without
        // blocking the WGC callback.
        unsafe {
            self.ctx.CopySubresourceRegion(
                &pair.textures[next],
                0,
                0,
                0,
                0,
                frame_tex,
                0,
                Some(&raw const src_box),
            );
            self.ctx.Flush();
        }
        pair.incoming = Some(next);
        pair.latest = Some(next);
        Ok(Some((w, h)))
    }

    /// Consumes a newly copied incoming GPU texture on the reader thread and runs the 4-byte
    /// compute diff shader against the previously inspected texture.
    /// Returns `Ok(None)` when no unconsumed incoming frame is queued.
    pub fn consume_and_diff(&mut self) -> Result<Option<Ingest>, String> {
        let Some(pair) = self.pair.as_mut() else {
            return Ok(None);
        };
        let Some(next) = pair.incoming.take() else {
            return Ok(None);
        };
        let (w, h) = (pair.width, pair.height);
        if !pair.has_inspected {
            pair.inspected = next;
            pair.has_inspected = true;
            pair.latest = Some(next);
            return Ok(Some(Ingest::Changed {
                width: w,
                height: h,
            }));
        }

        // Dispatch GPU diff shader comparing `textures[inspected]` vs `textures[next]` -> 4-byte flag.
        let params: [u32; 4] = [w, h, 0, h];
        upload_cb(&self.ctx, &self.cb_16, &params)?;
        let srvs = [
            Some(pair.srvs[pair.inspected].clone()),
            Some(pair.srvs[next].clone()),
        ];
        let uavs = [Some(self.flag_uav.clone())];
        let cbs = [Some(self.cb_16.clone())];
        let clear_srvs: [Option<ID3D11ShaderResourceView>; 2] = [None, None];
        let clear_uavs: [Option<ID3D11UnorderedAccessView>; 1] = [None];
        // SAFETY: All bound resources match `DIFF_HLSL` slots; each thread checks 4 pixels wide.
        unsafe {
            self.ctx
                .ClearUnorderedAccessViewUint(&self.flag_uav, &[0, 0, 0, 0]);
            self.ctx.CSSetShader(&self.diff_cs, None);
            self.ctx.CSSetConstantBuffers(0, Some(&cbs));
            self.ctx.CSSetShaderResources(0, Some(&srvs));
            self.ctx
                .CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);
            self.ctx.Dispatch(w.div_ceil(64), h.div_ceil(16), 1);
            self.ctx.CSSetShaderResources(0, Some(&clear_srvs));
            self.ctx
                .CSSetUnorderedAccessViews(0, 1, Some(clear_uavs.as_ptr()), None);
            self.ctx.CopyResource(&self.flag_staging, &self.flag_gpu);
        }
        let mapped = map_read_no_spin(&self.ctx, &self.flag_staging, true, "Map diff flag")?;
        // SAFETY: `flag_staging` is at least 4 bytes and currently mapped for read.
        let changed = unsafe {
            let val = *mapped.pData.cast::<u32>();
            self.ctx.Unmap(&self.flag_staging, 0);
            val != 0
        };
        if changed {
            pair.inspected = next;
            pair.latest = Some(next);
            Ok(Some(Ingest::Changed {
                width: w,
                height: h,
            }))
        } else {
            pair.latest = Some(pair.inspected);
            Ok(Some(Ingest::Unchanged))
        }
    }

    /// Copies the client rect `(left, top, w, h)` of `frame_tex` on GPU and runs the 4-byte
    /// diff compute shader against the previously inspected GPU frame.
    pub fn ingest(
        &mut self,
        frame_tex: &ID3D11Texture2D,
        rect: (u32, u32, u32, u32),
    ) -> Result<Ingest, String> {
        if self.copy_incoming(frame_tex, rect)?.is_none() {
            return Ok(Ingest::Unchanged);
        }
        Ok(self.consume_and_diff()?.unwrap_or(Ingest::Unchanged))
    }

    /// Probes the left shop-menu region directly on GPU (4-byte readback) to reject non-shop
    /// screens without reading back the lower portion of the frame.
    pub fn has_shop_menu(&mut self) -> Result<bool, String> {
        let pair = self
            .pair
            .as_ref()
            .filter(|p| p.has_inspected)
            .ok_or_else(|| "no resident frame".to_owned())?;
        let Some((x_end, y_start, y_end, stride_y)) = shop_probe_bounds(pair.width, pair.height)
        else {
            return Ok(false);
        };
        let rows = (y_end - y_start).div_ceil(stride_y);
        let params: [u32; 4] = [x_end, y_start, y_end, stride_y];
        upload_cb(&self.ctx, &self.cb_16, &params)?;
        let srvs = [Some(pair.srvs[pair.inspected].clone())];
        let uavs = [Some(self.flag_uav.clone())];
        let cbs = [Some(self.cb_16.clone())];
        let clear_srvs: [Option<ID3D11ShaderResourceView>; 1] = [None];
        let clear_uavs: [Option<ID3D11UnorderedAccessView>; 1] = [None];
        // SAFETY: All bound resources match `SHOP_PROBE_HLSL` slots.
        unsafe {
            self.ctx
                .ClearUnorderedAccessViewUint(&self.flag_uav, &[0, 0, 0, 0]);
            self.ctx.CSSetShader(&self.probe_cs, None);
            self.ctx.CSSetConstantBuffers(0, Some(&cbs));
            self.ctx.CSSetShaderResources(0, Some(&srvs));
            self.ctx
                .CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);
            self.ctx.Dispatch(rows.div_ceil(64), 1, 1);
            self.ctx.CSSetShaderResources(0, Some(&clear_srvs));
            self.ctx
                .CSSetUnorderedAccessViews(0, 1, Some(clear_uavs.as_ptr()), None);
            self.ctx.CopyResource(&self.flag_staging, &self.flag_gpu);
        }
        let mapped = map_read_no_spin(&self.ctx, &self.flag_staging, true, "Map probe flag")?;
        // SAFETY: `flag_staging` is at least 4 bytes and currently mapped for read.
        let found = unsafe {
            let val = *mapped.pData.cast::<u32>();
            self.ctx.Unmap(&self.flag_staging, 0);
            val != 0
        };
        Ok(found)
    }

    /// Crops `(src_x, src_y, src_w, src_h)` from the reader-inspected GPU frame, resizes it on
    /// GPU to `(dst_w, dst_h)` with `mode`, and unpacks RGB bytes into reusable `out_rgb`.
    pub fn read_roi_into(
        &mut self,
        (src_x, src_y, src_w, src_h): (u32, u32, u32, u32),
        (dst_w, dst_h): (u32, u32),
        mode: FilterMode,
        out_rgb: &mut Vec<u8>,
    ) -> Result<(), String> {
        let pair = self
            .pair
            .as_ref()
            .filter(|p| p.has_inspected)
            .ok_or_else(|| "no resident frame".to_owned())?;
        let count = (dst_w as usize) * (dst_h as usize);
        let Some(copy_box) = roi_copy_box(count) else {
            out_rgb.clear();
            return Ok(());
        };
        self.roi_out.ensure(&self.device, count)?;
        let params: [u32; 8] = [src_x, src_y, src_w, src_h, dst_w, dst_h, mode as u32, 0];
        upload_cb(&self.ctx, &self.cb_32, &params)?;
        let srvs = [Some(pair.srvs[pair.inspected].clone())];
        let uavs = [Some(self.roi_out.uav.clone())];
        let cbs = [Some(self.cb_32.clone())];
        let clear_srvs: [Option<ID3D11ShaderResourceView>; 1] = [None];
        let clear_uavs: [Option<ID3D11UnorderedAccessView>; 1] = [None];
        // SAFETY: `roi_out` has capacity >= `count` u32 elements; `copy_box` covers exact `count * 4` bytes.
        unsafe {
            self.ctx.CSSetShader(&self.roi_cs, None);
            self.ctx.CSSetConstantBuffers(0, Some(&cbs));
            self.ctx.CSSetShaderResources(0, Some(&srvs));
            self.ctx
                .CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);
            self.ctx.Dispatch(dst_w.div_ceil(16), dst_h.div_ceil(16), 1);
            self.ctx.CSSetShaderResources(0, Some(&clear_srvs));
            self.ctx
                .CSSetUnorderedAccessViews(0, 1, Some(clear_uavs.as_ptr()), None);
            self.ctx.CopySubresourceRegion(
                &self.roi_out.staging,
                0,
                0,
                0,
                0,
                &self.roi_out.gpu,
                0,
                Some(&raw const copy_box),
            );
        }
        let mapped = map_read_no_spin(&self.ctx, &self.roi_out.staging, true, "Map roi staging")?;
        // SAFETY: `mapped.pData` holds `count` packed RGB `u32` pixels until `Unmap`.
        unsafe {
            let packed = std::slice::from_raw_parts(mapped.pData.cast::<u32>(), count);
            unpack_packed_rgb(packed, out_rgb);
            self.ctx.Unmap(&self.roi_out.staging, 0);
        }
        Ok(())
    }

    /// Batches the top-bar ROI resize readback and left shop-menu probe into a single GPU flush
    /// and non-blocking sync, avoiding two separate GPU-to-CPU stalls on non-target probes.
    pub fn probe_top_strip_and_shop(
        &mut self,
        src_rect: (u32, u32, u32, u32),
        (dst_w, dst_h): (u32, u32),
        mode: FilterMode,
        out_rgb: &mut Vec<u8>,
    ) -> Result<bool, String> {
        let pair = self
            .pair
            .as_ref()
            .filter(|p| p.has_inspected)
            .ok_or_else(|| "no resident frame".to_owned())?;
        let count = (dst_w as usize) * (dst_h as usize);
        let Some(copy_box) = roi_copy_box(count) else {
            out_rgb.clear();
            return self.has_shop_menu();
        };
        let (pair_w, pair_h) = (pair.width, pair.height);
        let inspected_srv = pair.srvs[pair.inspected].clone();
        self.roi_out.ensure(&self.device, count)?;

        let (src_x, src_y, src_w, src_h) = src_rect;
        let roi_params: [u32; 8] = [src_x, src_y, src_w, src_h, dst_w, dst_h, mode as u32, 0];
        upload_cb(&self.ctx, &self.cb_32, &roi_params)?;

        let shop_bounds = shop_probe_bounds(pair_w, pair_h);
        if let Some((x_end, y_start, y_end, stride_y)) = shop_bounds {
            let probe_params: [u32; 4] = [x_end, y_start, y_end, stride_y];
            upload_cb(&self.ctx, &self.cb_16, &probe_params)?;
        }

        let srvs = [Some(inspected_srv)];
        let roi_uavs = [Some(self.roi_out.uav.clone())];
        let roi_cbs = [Some(self.cb_32.clone())];
        let flag_uavs = [Some(self.flag_uav.clone())];
        let flag_cbs = [Some(self.cb_16.clone())];
        let clear_srvs: [Option<ID3D11ShaderResourceView>; 1] = [None];
        let clear_uavs: [Option<ID3D11UnorderedAccessView>; 1] = [None];

        // SAFETY: Both compute passes read the same immutable inspected SRV and write to distinct
        // UAV/staging buffers before one shared flush and non-blocking readback.
        unsafe {
            self.ctx.CSSetShader(&self.roi_cs, None);
            self.ctx.CSSetConstantBuffers(0, Some(&roi_cbs));
            self.ctx.CSSetShaderResources(0, Some(&srvs));
            self.ctx
                .CSSetUnorderedAccessViews(0, 1, Some(roi_uavs.as_ptr()), None);
            self.ctx.Dispatch(dst_w.div_ceil(16), dst_h.div_ceil(16), 1);
            self.ctx
                .CSSetUnorderedAccessViews(0, 1, Some(clear_uavs.as_ptr()), None);
            self.ctx.CopySubresourceRegion(
                &self.roi_out.staging,
                0,
                0,
                0,
                0,
                &self.roi_out.gpu,
                0,
                Some(&raw const copy_box),
            );

            if let Some((_, y_start, y_end, stride_y)) = shop_bounds {
                let rows = (y_end - y_start).div_ceil(stride_y);
                self.ctx
                    .ClearUnorderedAccessViewUint(&self.flag_uav, &[0, 0, 0, 0]);
                self.ctx.CSSetShader(&self.probe_cs, None);
                self.ctx.CSSetConstantBuffers(0, Some(&flag_cbs));
                self.ctx
                    .CSSetUnorderedAccessViews(0, 1, Some(flag_uavs.as_ptr()), None);
                self.ctx.Dispatch(rows.div_ceil(64), 1, 1);
                self.ctx
                    .CSSetUnorderedAccessViews(0, 1, Some(clear_uavs.as_ptr()), None);
                self.ctx.CopyResource(&self.flag_staging, &self.flag_gpu);
            }

            self.ctx.CSSetShaderResources(0, Some(&clear_srvs));
        }

        let mapped_roi =
            map_read_no_spin(&self.ctx, &self.roi_out.staging, true, "Map probe strip")?;
        // SAFETY: `mapped_roi.pData` holds `count` packed RGB `u32` pixels until `Unmap`.
        unsafe {
            let packed = std::slice::from_raw_parts(mapped_roi.pData.cast::<u32>(), count);
            unpack_packed_rgb(packed, out_rgb);
            self.ctx.Unmap(&self.roi_out.staging, 0);
        }

        let has_shop = if shop_bounds.is_some() {
            let mapped_flag = map_read_no_spin(
                &self.ctx,
                &self.flag_staging,
                false,
                "Map batched shop flag",
            )?;
            // SAFETY: `flag_staging` holds at least 4 bytes until `Unmap`.
            unsafe {
                let val = *mapped_flag.pData.cast::<u32>();
                self.ctx.Unmap(&self.flag_staging, 0);
                val != 0
            }
        } else {
            false
        };
        Ok(has_shop)
    }

    /// Reads back the latest GPU-resident client frame at native resolution on demand
    /// (for MCP screenshot capture). Allocates a transient staging texture and drops it
    /// immediately so idle processes do not retain a 12+ MB staging buffer.
    pub fn readback_full(&mut self) -> Result<Option<RgbImage>, String> {
        let Some(pair) = self.pair.as_ref() else {
            return Ok(None);
        };
        let Some(slot) = pair.latest else {
            return Ok(None);
        };
        let (w, h) = (pair.width, pair.height);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex = None;
        // SAFETY: `desc` describes a valid CPU-readable RGBA8 staging texture.
        unsafe {
            self.device
                .CreateTexture2D(&raw const desc, None, Some(&raw mut tex))
        }
        .map_err(|e| format!("CreateTexture2D full staging: {e}"))?;
        let staging = tex.ok_or_else(|| "CreateTexture2D full staging None".to_owned())?;
        let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
        // SAFETY: `staging` matches `pair.textures[slot]` dimensions `(w, h)` and format RGBA8.
        unsafe {
            self.ctx.CopyResource(&staging, &pair.textures[slot]);
        }
        let mapped = map_read_no_spin(&self.ctx, &staging, true, "Map full staging")?;
        // SAFETY: `mapped.pData` is valid for `h` rows of stride `mapped.RowPitch` until `Unmap`.
        unsafe {
            let pitch = mapped.RowPitch as usize;
            let raw = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), (h as usize) * pitch);
            let row_bytes = (w as usize) * 4;
            for y in 0..h as usize {
                let row = &raw[y * pitch..y * pitch + row_bytes];
                for px in row.as_chunks::<4>().0 {
                    rgb.extend_from_slice(&px[..3]);
                }
            }
            self.ctx.Unmap(&staging, 0);
        }
        drop(staging);
        // SAFETY: Flushing the immediate context and trimming DXGI releases the transient
        // staging texture instead of holding it in the driver pool.
        unsafe {
            self.ctx.Flush();
            if let Ok(dxgi) = self.device.cast::<IDXGIDevice3>() {
                dxgi.Trim();
            }
        }
        Ok(RgbImage::from_raw(w, h, rgb))
    }

    /// Creates a standalone D3D11 hardware device + pipeline (for benchmarks and unit tests).
    pub fn standalone() -> Result<Self, String> {
        use windows::Win32::{
            Foundation::HMODULE,
            Graphics::{
                Direct3D::{
                    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0,
                    D3D_FEATURE_LEVEL_11_1,
                },
                Direct3D11::{
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
                },
            },
        };
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut level = D3D_FEATURE_LEVEL::default();
        let mut ctx = None;
        // SAFETY: Local output pointers remain valid for the duration of `D3D11CreateDevice`.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&raw mut device),
                Some(&raw mut level),
                Some(&raw mut ctx),
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
        }
        Self::new(
            device.ok_or_else(|| "device None".to_owned())?,
            ctx.ok_or_else(|| "ctx None".to_owned())?,
        )
    }

    /// Uploads an `RgbImage` into a GPU RGBA8 `ID3D11Texture2D` on this pipeline's device
    /// (used for tests and benchmarks).
    pub fn upload_rgb(&self, image: &RgbImage) -> Result<ID3D11Texture2D, String> {
        let (w, h) = image.dimensions();
        let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for &[r, g, b] in image.as_raw().as_chunks::<3>().0 {
            rgba.push(r);
            rgba.push(g);
            rgba.push(b);
            rgba.push(255);
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA {
            pSysMem: rgba.as_ptr().cast::<c_void>(),
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        // SAFETY: `rgba` holds `w * h * 4` bytes matching `desc` and `init.SysMemPitch`.
        unsafe {
            self.device
                .CreateTexture2D(&raw const desc, Some(&raw const init), Some(&raw mut tex))
        }
        .map_err(|e| format!("CreateTexture2D upload: {e}"))?;
        tex.ok_or_else(|| "CreateTexture2D upload None".to_owned())
    }
}

/// Computes the GPU filter mode and target normalized dimensions `(norm_w, norm_h)` for a
/// client area of `(width, height)` matching `screen::normalize` (never upscaling frames narrower
/// than `1500` wide).
pub fn normalize_plan(width: u32, height: u32) -> (u32, u32, FilterMode) {
    let norm_w = crate::screen::width_read_at(width as f32).min(width);
    if width == norm_w {
        return (width, height, FilterMode::Copy);
    }
    let norm_h = (height as f32 * norm_w as f32 / width as f32).round() as u32;
    let mode = if width as f32 > norm_w as f32 * 1.075 {
        FilterMode::Triangle
    } else {
        FilterMode::CatmullRom
    };
    (norm_w, norm_h, mode)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn fixture(name: &str) -> RgbImage {
        image::open(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name),
        )
        .expect("fixture opens")
        .to_rgb8()
    }

    #[test]
    fn gpu_diff_detects_static_and_single_lsb_change_and_reads_back_exact() {
        let mut pipe = CapturePipeline::standalone().expect("D3D11 pipeline initializes");
        let base = RgbImage::from_fn(2370, 1333, |x, y| {
            [(x % 251) as u8, (y % 241) as u8, ((x + y) % 239) as u8].into()
        });
        let tex_a = pipe.upload_rgb(&base).expect("upload base");
        assert_eq!(
            pipe.ingest(&tex_a, (0, 0, 2370, 1333)).expect("ingest 1"),
            Ingest::Changed {
                width: 2370,
                height: 1333
            },
            "first frame is always Changed"
        );
        assert_eq!(
            pipe.ingest(&tex_a, (0, 0, 2370, 1333)).expect("ingest 2"),
            Ingest::Unchanged,
            "identical frame is skipped as Unchanged"
        );
        let full = pipe
            .readback_full()
            .expect("readback succeeds")
            .expect("resident frame exists");
        assert_eq!(
            full, base,
            "on-demand full readback matches pixel-for-pixel"
        );

        let mut modified = base;
        let p = modified.get_pixel_mut(1999, 1111);
        p.0[1] = p.0[1].wrapping_add(1);
        let tex_b = pipe.upload_rgb(&modified).expect("upload modified");
        assert_eq!(
            pipe.ingest(&tex_b, (0, 0, 2370, 1333)).expect("ingest 3"),
            Ingest::Changed {
                width: 2370,
                height: 1333
            },
            "single 1-LSB pixel change is detected"
        );
        assert_eq!(
            pipe.ingest(&tex_b, (0, 0, 2370, 1333)).expect("ingest 4"),
            Ingest::Unchanged,
            "repeating modified frame is Unchanged"
        );

        let mut tail_modified = modified;
        let tail = tail_modified.get_pixel_mut(2369, 1332);
        tail.0[2] = tail.0[2].wrapping_add(1);
        let tex_c = pipe
            .upload_rgb(&tail_modified)
            .expect("upload tail modified");
        assert_eq!(
            pipe.ingest(&tex_c, (0, 0, 2370, 1333)).expect("ingest 5"),
            Ingest::Changed {
                width: 2370,
                height: 1333
            },
            "1-LSB pixel change at non-multiple-of-4 right edge (2369, 1332) is detected"
        );
    }

    #[test]
    fn gpu_roi_normalize_matches_cpu_and_recognizes_identically() {
        let mut pipe = CapturePipeline::standalone().expect("D3D11 pipeline initializes");
        let img = fixture("items-16x9-list-top.png");
        let (w, h) = img.dimensions();
        let tex = pipe.upload_rgb(&img).expect("upload fixture");
        pipe.ingest(&tex, (0, 0, w, h)).expect("ingest fixture");

        let (norm_w, norm_h, mode) = normalize_plan(w, h);
        let mut buf = Vec::new();
        pipe.read_roi_into((0, 0, w, h), (norm_w, norm_h), mode, &mut buf)
            .expect("gpu normalize");
        let gpu_norm = RgbImage::from_raw(norm_w, norm_h, buf).expect("valid normalized image");
        let cpu_norm = crate::screen::normalize(&img).into_owned();
        assert_eq!(
            gpu_norm.dimensions(),
            cpu_norm.dimensions(),
            "normalized dimensions match"
        );
        let max_diff = gpu_norm
            .as_raw()
            .iter()
            .zip(cpu_norm.as_raw())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        assert!(max_diff <= 2, "GPU normalize max pixel diff was {max_diff}");

        let rec = crate::Recognizer::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("data"))
            .expect("data loads");
        assert_eq!(
            rec.read_frame(&gpu_norm),
            rec.read_frame(&cpu_norm),
            "recognition on GPU-normalized frame matches CPU-normalized frame"
        );
    }

    #[test]
    fn gpu_shop_probe_distinguishes_shop_from_other_screens() {
        let mut pipe = CapturePipeline::standalone().expect("D3D11 pipeline initializes");
        let shop = fixture("shops/daikessen.png");
        let tex_shop = pipe.upload_rgb(&shop).expect("upload shop");
        pipe.ingest(&tex_shop, (0, 0, shop.width(), shop.height()))
            .expect("ingest shop");
        assert!(
            pipe.has_shop_menu().expect("probe shop"),
            "shop has navy menu"
        );

        let home = fixture("other/home.png");
        let tex_home = pipe.upload_rgb(&home).expect("upload home");
        pipe.ingest(&tex_home, (0, 0, home.width(), home.height()))
            .expect("ingest home");
        assert!(
            !pipe.has_shop_menu().expect("probe home"),
            "home screen has no shop menu"
        );
    }

    #[test]
    fn d3d11_multithread_protection_is_enabled() {
        let pipe = CapturePipeline::standalone().expect("D3D11 pipeline initializes");
        let mt: ID3D11Multithread = pipe
            .ctx
            .cast()
            .expect("immediate context implements ID3D11Multithread");
        // SAFETY: `GetMultithreadProtected` has no preconditions on a valid `ID3D11Multithread`.
        let protected = unsafe { mt.GetMultithreadProtected().as_bool() };
        assert!(
            protected,
            "D3D11 immediate context must have multithread protection enabled"
        );
    }

    #[test]
    fn same_device_distinguishes_matching_and_different_devices() {
        let pipe_a = CapturePipeline::standalone().expect("first D3D11 pipeline initializes");
        let pipe_b = CapturePipeline::standalone().expect("second D3D11 pipeline initializes");
        assert!(
            pipe_a.same_device(&pipe_a.device),
            "pipeline matches its own D3D11 device"
        );
        assert!(
            !pipe_a.same_device(&pipe_b.device),
            "pipeline rejects a distinct D3D11 device"
        );
    }

    #[test]
    fn unpack_packed_rgb_handles_aligned_and_remainder_pixels_and_reuses_buffer() {
        let mut out = Vec::new();
        for count in [0usize, 1, 2, 3, 4, 5, 7, 16, 19] {
            let packed: Vec<u32> = (0..count)
                .map(|i| {
                    let r = ((i * 3) % 256) as u32;
                    let g = ((i * 5 + 17) % 256) as u32;
                    let b = ((i * 7 + 91) % 256) as u32;
                    r | (g << 8) | (b << 16) | (0xAA << 24)
                })
                .collect();
            let expected: Vec<u8> = packed
                .iter()
                .flat_map(|&p| {
                    [
                        (p & 0xFF) as u8,
                        ((p >> 8) & 0xFF) as u8,
                        ((p >> 16) & 0xFF) as u8,
                    ]
                })
                .collect();
            unpack_packed_rgb(&packed, &mut out);
            assert_eq!(out, expected, "exact RGB unpack for {count} pixels");
        }
        // Re-running with the same length reuses the buffer allocation in place.
        let cap_before = out.capacity();
        let ptr_before = out.as_ptr();
        let same_len = vec![0x0011_2233u32; 19];
        unpack_packed_rgb(&same_len, &mut out);
        assert_eq!(out.capacity(), cap_before);
        assert_eq!(out.as_ptr(), ptr_before);
        assert_eq!(&out[..3], &[0x33, 0x22, 0x11]);
    }

    #[test]
    fn async_copy_incoming_and_consumer_diff_double_buffer_handoff() {
        let mut pipe = CapturePipeline::standalone().expect("D3D11 pipeline initializes");
        let base = RgbImage::from_fn(320, 180, |x, y| {
            [(x % 251) as u8, (y % 179) as u8, ((x + y) % 239) as u8].into()
        });
        let mut lsb_changed = base.clone();
        lsb_changed.get_pixel_mut(123, 77).0[2] ^= 1;
        let mut newer = base.clone();
        newer.get_pixel_mut(45, 99).0[0] = newer.get_pixel(45, 99).0[0].wrapping_add(5);

        let tex_base = pipe.upload_rgb(&base).expect("upload base");
        let tex_lsb = pipe.upload_rgb(&lsb_changed).expect("upload lsb");
        let tex_newer = pipe.upload_rgb(&newer).expect("upload newer");

        // Producer copies incoming without diffing; readback_full already reflects latest copy.
        assert_eq!(
            pipe.copy_incoming(&tex_base, (0, 0, 320, 180))
                .expect("copy base"),
            Some((320, 180))
        );
        assert_eq!(pipe.dimensions(), Some((320, 180)));
        assert_eq!(pipe.inspected_dimensions(), None);
        assert_eq!(
            pipe.readback_full().expect("readback before consume"),
            Some(base.clone()),
            "readback_full returns freshly copied incoming texture even before reader consumes"
        );

        // Consumer consumes first incoming texture as Changed; second consume with no incoming is None.
        assert_eq!(
            pipe.consume_and_diff().expect("consume 1"),
            Some(Ingest::Changed {
                width: 320,
                height: 180,
            })
        );
        assert_eq!(pipe.inspected_dimensions(), Some((320, 180)));
        assert_eq!(pipe.consume_and_diff().expect("consume empty"), None);

        // Identical frame copied into incoming -> consumer detects Unchanged.
        pipe.copy_incoming(&tex_base, (0, 0, 320, 180))
            .expect("copy identical");
        assert_eq!(
            pipe.consume_and_diff().expect("consume identical"),
            Some(Ingest::Unchanged)
        );

        // 1-LSB change copied into incoming -> readback_full sees it immediately, then
        // overwriting incoming before consume replaces only the incoming slot (inspected stays base).
        pipe.copy_incoming(&tex_lsb, (0, 0, 320, 180))
            .expect("copy lsb");
        assert_eq!(
            pipe.readback_full().expect("readback lsb"),
            Some(lsb_changed),
            "readback_full sees unconsumed incoming frame"
        );
        pipe.copy_incoming(&tex_newer, (0, 0, 320, 180))
            .expect("overwrite incoming with newer");
        assert_eq!(
            pipe.readback_full().expect("readback newer"),
            Some(newer.clone()),
            "overwriting incoming updates latest readback"
        );
        assert_eq!(
            pipe.consume_and_diff().expect("consume newer"),
            Some(Ingest::Changed {
                width: 320,
                height: 180,
            }),
            "consumer compares latest incoming against untouched inspected baseline"
        );
        let mut roi = Vec::new();
        pipe.read_roi_into((0, 0, 320, 180), (320, 180), FilterMode::Copy, &mut roi)
            .expect("roi reads new inspected texture");
        assert_eq!(roi, newer.into_raw());
    }

    #[test]
    fn map_poll_action_yields_then_sleeps_then_falls_back() {
        assert_eq!(
            map_poll_action(0),
            MapPollAction::Yield,
            "first retry yields for sub-millisecond ops"
        );
        assert_eq!(
            map_poll_action(1),
            MapPollAction::Yield,
            "second retry still yields"
        );
        assert_eq!(
            map_poll_action(2),
            MapPollAction::Sleep(Duration::from_millis(1)),
            "subsequent retries sleep 1 ms to prevent CPU spin"
        );
        assert_eq!(
            map_poll_action(MAP_MAX_POLL_ATTEMPTS - 1),
            MapPollAction::Sleep(Duration::from_millis(1)),
            "last non-blocking retry sleeps 1 ms"
        );
        assert_eq!(
            map_poll_action(MAP_MAX_POLL_ATTEMPTS),
            MapPollAction::BlockingFallback,
            "safety ceiling falls back to blocking map"
        );
    }

    #[test]
    fn roi_copy_box_uses_exact_byte_span_and_rejects_empty() {
        assert_eq!(roi_copy_box(0), None, "zero-pixel ROI needs no copy box");
        let strip = roi_copy_box(1920 * 98).expect("non-empty ROI returns box");
        assert_eq!(strip.left, 0, "copy starts at byte 0");
        assert_eq!(
            strip.right,
            1920 * 98 * 4,
            "copy ends at exact packed u32 byte count"
        );
        assert_eq!(
            (strip.top, strip.bottom, strip.front, strip.back),
            (0, 1, 0, 1),
            "1D buffer box spans single row and slice"
        );
    }

    #[test]
    fn probe_top_strip_and_shop_matches_separate_roi_and_shop_probe() {
        let mut pipe = CapturePipeline::standalone().expect("D3D11 pipeline initializes");
        for (name, expected_shop) in [("shops/daikessen.png", true), ("other/home.png", false)] {
            let img = fixture(name);
            let (w, h) = img.dimensions();
            let tex = pipe.upload_rgb(&img).expect("upload fixture");
            pipe.ingest(&tex, (0, 0, w, h)).expect("ingest fixture");

            let (norm_w, norm_h, mode) = normalize_plan(w, h);
            let norm_u = crate::screen::unit(norm_w, norm_h);
            let strip_h = ((0.09 * norm_u).ceil() as u32).clamp(64, norm_h);
            let src_strip_h =
                ((strip_h as f32 * h as f32 / norm_h as f32).ceil() as u32).clamp(1, h);

            let mut separate_buf = Vec::new();
            pipe.read_roi_into(
                (0, 0, w, src_strip_h),
                (norm_w, strip_h),
                mode,
                &mut separate_buf,
            )
            .expect("separate read_roi_into succeeds");
            let separate_shop = pipe.has_shop_menu().expect("separate has_shop_menu");

            let mut batched_buf = Vec::new();
            let batched_shop = pipe
                .probe_top_strip_and_shop(
                    (0, 0, w, src_strip_h),
                    (norm_w, strip_h),
                    mode,
                    &mut batched_buf,
                )
                .expect("batched probe succeeds");

            assert_eq!(
                batched_shop, expected_shop,
                "{name}: batched shop probe matches expected"
            );
            assert_eq!(
                batched_shop, separate_shop,
                "{name}: batched shop flag matches separate has_shop_menu"
            );
            assert_eq!(
                batched_buf, separate_buf,
                "{name}: batched top-strip pixels are bit-identical to read_roi_into"
            );
        }
    }

    #[test]
    fn normalize_plan_keeps_1280_to_1499_unscaled_and_downscales_wider_frames() {
        assert_eq!(
            normalize_plan(1280, 960),
            (1280, 960, FilterMode::Copy),
            "1280x960 4:3 default copies 1:1 without upscaling"
        );
        assert_eq!(
            normalize_plan(1440, 1080),
            (1440, 1080, FilterMode::Copy),
            "1440x1080 4:3 copies 1:1 without upscaling"
        );
        assert_eq!(
            normalize_plan(1500, 844),
            (1500, 844, FilterMode::Copy),
            "1500 exact copies 1:1"
        );
        assert_eq!(
            normalize_plan(1700, 956),
            (1600, 900, FilterMode::CatmullRom),
            "1700 downscales sharply to 1600"
        );
        assert_eq!(
            normalize_plan(2222, 1250),
            (1920, 1080, FilterMode::Triangle),
            "2222 downscales smoothly to 1920"
        );
    }
}
