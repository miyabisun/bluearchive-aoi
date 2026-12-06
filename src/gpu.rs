//! GPU compute backend for batched icon NCC matching (D3D11 compute shaders on Windows,
//! graceful unavailable stub on other platforms).

/// Execution backend for batched `IconMatcher` scoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// Use the GPU compute backend when available, falling back to CPU otherwise.
    Auto,
    /// Force the GPU compute backend (falls back to CPU if no GPU device is available).
    Gpu,
    /// Force the CPU SIMD/GEMM path (used for verification and headless environments).
    Cpu,
}

/// Shared packed template buffers uploaded once per `IconBank` to the GPU backend.
pub(crate) struct BankUpload<'a> {
    pub num_templates: usize,
    pub coarse_pixels: usize,
    pub coarse_rgba: &'a [u32],
    pub fine_bounds: &'a [[u32; 4]],
    pub fine_rgba: &'a [u32],
}

/// Per-mask template metadata uploaded once per `IconMatcher` view sharing a `GpuBank`.
pub(crate) struct MaskUpload<'a> {
    pub num_templates: usize,
    pub mask_bit: u32,
    pub mask_words: usize,
    pub coarse_mask_bits: &'a [u32],
    pub coarse_meta: &'a [[f32; 4]],
    pub fine_meta: &'a [[f32; 4]],
}

#[cfg(windows)]
mod d3d11 {
    use std::ffi::c_void;
    use std::sync::{Mutex, OnceLock, PoisonError};

    use windows::{
        Win32::{
            Foundation::HMODULE,
            Graphics::{
                Direct3D::{
                    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0,
                    D3D_FEATURE_LEVEL_11_1, Fxc::D3DCompile, ID3DBlob,
                },
                Direct3D11::{
                    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE,
                    D3D11_BIND_UNORDERED_ACCESS, D3D11_BUFFER_DESC, D3D11_BUFFER_SRV,
                    D3D11_BUFFER_SRV_0, D3D11_BUFFER_SRV_1, D3D11_BUFFER_UAV,
                    D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD,
                    D3D11_MAPPED_SUBRESOURCE, D3D11_RESOURCE_MISC_BUFFER_STRUCTURED,
                    D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC,
                    D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_SUBRESOURCE_DATA,
                    D3D11_UAV_DIMENSION_BUFFER, D3D11_UNORDERED_ACCESS_VIEW_DESC,
                    D3D11_UNORDERED_ACCESS_VIEW_DESC_0, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
                    D3D11_USAGE_IMMUTABLE, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Buffer,
                    ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext,
                    ID3D11ShaderResourceView, ID3D11UnorderedAccessView,
                },
                Dxgi::{Common::DXGI_FORMAT_UNKNOWN, IDXGIDevice3},
            },
        },
        core::{Interface, PCSTR},
    };

    const COARSE_HLSL: &str = r"
cbuffer Params : register(b0) {
    uint num_templates;
    uint num_cards;
    uint num_pixels;
    uint mask_words;
};

StructuredBuffer<uint> coarse_rgba : register(t0);
StructuredBuffer<uint> mask_bits : register(t1);
StructuredBuffer<float4> t_meta : register(t2);
StructuredBuffer<float> x_rgb : register(t3);
StructuredBuffer<float2> x_px : register(t4);
RWStructuredBuffer<float> out_scores : register(u0);

[numthreads(64, 1, 1)]
void main(uint3 dtid : SV_DispatchThreadID) {
    uint t = dtid.x;
    uint b = dtid.y;
    if (t >= num_templates || b >= num_cards) {
        return;
    }
    float4 meta = t_meta[t];
    if (meta.w < 0.5) {
        out_scores[b * num_templates + t] = -1.0;
        return;
    }
    uint t_px_base = t * num_pixels;
    uint b_rgb_base = b * num_pixels * 3;
    uint b_px_base = b * num_pixels;
    uint mask_base = t * mask_words;
    float mean_t = meta.x;
    float dot_val = 0.0;
    float s1 = 0.0;
    float s2 = 0.0;
    for (uint w = 0; w < mask_words; ++w) {
        uint bits = mask_bits[mask_base + w];
        while (bits != 0) {
            uint bit = firstbitlow(bits);
            bits &= (bits - 1);
            uint p = w * 32 + bit;
            uint pt = coarse_rgba[t_px_base + p];
            float tr = (float)(pt & 0xFFu) - mean_t;
            float tg = (float)((pt >> 8) & 0xFFu) - mean_t;
            float tb = (float)((pt >> 16) & 0xFFu) - mean_t;
            uint k = p * 3;
            dot_val += tr * x_rgb[b_rgb_base + k]
                     + tg * x_rgb[b_rgb_base + k + 1]
                     + tb * x_rgb[b_rgb_base + k + 2];
            float2 st = x_px[b_px_base + p];
            s1 += st.x;
            s2 += st.y;
        }
    }
    float var_i = s2 - s1 * s1 * meta.z;
    out_scores[b * num_templates + t] = (var_i > 0.0) ? ((dot_val * meta.y) * rsqrt(var_i)) : -1.0;
}
";

    const FINE_HLSL: &str = r"
cbuffer FineParams : register(b0) {
    uint num_jobs;
    uint mask_bit;
    uint sample_w;
    uint sample_h;
};

StructuredBuffer<uint> fine_rgba : register(t0);
StructuredBuffer<float4> fine_meta : register(t1);
StructuredBuffer<uint> samples_rgba : register(t2);
StructuredBuffer<uint4> jobs : register(t3);
StructuredBuffer<uint4> fine_bounds : register(t4);
RWStructuredBuffer<float> out_scores : register(u0);

groupshared float3 sh_acc[64];
groupshared float3 sh_tpl[64];

[numthreads(64, 1, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint job_idx = gid.x;
    uint lane = gtid.x;
    if (job_idx >= num_jobs) {
        return;
    }
    uint4 job = jobs[job_idx];
    uint sample_idx = job.x;
    uint tpl_idx = job.y;
    uint ox = job.z & 0xFFFFu;
    uint oy = job.z >> 16;
    uint from_row = job.w;

    uint4 bounds = fine_bounds[tpl_idx];
    uint tpl_base = bounds.x;
    uint x0 = bounds.y & 0xFFFFu;
    uint y0 = bounds.y >> 16;
    uint bw = bounds.z & 0xFFFFu;
    uint bh = bounds.z >> 16;
    uint box_pixels = bounds.w;
    uint sample_base = sample_idx * sample_w * sample_h;

    if (from_row == 0) {
        float4 meta = fine_meta[tpl_idx];
        if (meta.w < 0.5) {
            if (lane == 0) {
                out_scores[job_idx] = -1.0;
            }
            return;
        }

        float sti = 0.0;
        float si = 0.0;
        float sii = 0.0;
        for (uint p = lane; p < box_pixels; p += 64) {
            uint pt = fine_rgba[tpl_base + p];
            if ((pt & mask_bit) != 0) {
                float tr = (float)(pt & 0xFFu);
                float tg = (float)((pt >> 8) & 0xFFu);
                float tb = (float)((pt >> 16) & 0xFFu);
                uint ly = p / bw;
                uint lx = p - ly * bw;
                uint ps = samples_rgba[sample_base + (oy + y0 + ly) * sample_w + (ox + x0 + lx)];
                float xr = (float)(ps & 0xFFu);
                float xg = (float)((ps >> 8) & 0xFFu);
                float xb = (float)((ps >> 16) & 0xFFu);
                sti += tr * xr + tg * xg + tb * xb;
                si += xr + xg + xb;
                sii += xr * xr + xg * xg + xb * xb;
            }
        }

        sh_acc[lane] = float3(sti, si, sii);
        GroupMemoryBarrierWithGroupSync();

        [unroll]
        for (uint stride = 32; stride > 0; stride >>= 1) {
            if (lane < stride) {
                sh_acc[lane] += sh_acc[lane + stride];
            }
            GroupMemoryBarrierWithGroupSync();
        }

        if (lane == 0) {
            float3 tot = sh_acc[0];
            float var_i = tot.z - tot.y * tot.y * meta.z;
            float num = (tot.x - meta.x * tot.y) * meta.y;
            out_scores[job_idx] = (var_i > 0.0) ? (num * rsqrt(var_i)) : -1.0;
        }
        return;
    }

    uint start_ly = (from_row > y0) ? (from_row - y0) : 0u;
    if (start_ly >= bh || bw == 0) {
        if (lane == 0) {
            out_scores[job_idx] = -1.0;
        }
        return;
    }
    uint start_p = start_ly * bw;
    float sti = 0.0;
    float si = 0.0;
    float sii = 0.0;
    float n = 0.0;
    float st = 0.0;
    float stt = 0.0;
    for (uint p = start_p + lane; p < box_pixels; p += 64) {
        uint pt = fine_rgba[tpl_base + p];
        if ((pt & mask_bit) != 0) {
            float tr = (float)(pt & 0xFFu);
            float tg = (float)((pt >> 8) & 0xFFu);
            float tb = (float)((pt >> 16) & 0xFFu);
            uint ly = p / bw;
            uint lx = p - ly * bw;
            uint ps = samples_rgba[sample_base + (oy + y0 + ly) * sample_w + (ox + x0 + lx)];
            float xr = (float)(ps & 0xFFu);
            float xg = (float)((ps >> 8) & 0xFFu);
            float xb = (float)((ps >> 16) & 0xFFu);
            n += 3.0;
            st += tr + tg + tb;
            stt += tr * tr + tg * tg + tb * tb;
            sti += tr * xr + tg * xg + tb * xb;
            si += xr + xg + xb;
            sii += xr * xr + xg * xg + xb * xb;
        }
    }

    sh_acc[lane] = float3(sti, si, sii);
    sh_tpl[lane] = float3(n, st, stt);
    GroupMemoryBarrierWithGroupSync();

    [unroll]
    for (uint stride = 32; stride > 0; stride >>= 1) {
        if (lane < stride) {
            sh_acc[lane] += sh_acc[lane + stride];
            sh_tpl[lane] += sh_tpl[lane + stride];
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (lane == 0) {
        float3 tot = sh_acc[0];
        float3 tpl = sh_tpl[0];
        float inv_n = 1.0 / max(tpl.x, 1.0);
        float var_t = tpl.z - tpl.y * tpl.y * inv_n;
        float var_i = tot.z - tot.y * tot.y * inv_n;
        out_scores[job_idx] = (tpl.x >= 30.0 && var_t > 0.0 && var_i > 0.0)
            ? ((tot.x - tpl.y * tot.y * inv_n) * rsqrt(var_t * var_i))
            : -1.0;
    }
}
";

    /// Wrapper allowing D3D11 COM handles to be stored in `OnceLock` and guarded by `Mutex`.
    struct SendSync<T>(T);
    // SAFETY: D3D11 devices and immutable buffers/SRVs are thread-safe to share; mutable
    // `ID3D11DeviceContext` and scratch buffers are only accessed while holding `ComputeHub::lock`.
    unsafe impl<T> Send for SendSync<T> {}
    // SAFETY: Same as `Send`; all context operations are serialized through a `Mutex`.
    unsafe impl<T> Sync for SendSync<T> {}

    /// Compiles an HLSL `cs_5_0` compute shader into DXBC bytecode.
    pub fn compile_cs(source: &str) -> Result<Vec<u8>, String> {
        let mut blob: Option<ID3DBlob> = None;
        let mut err: Option<ID3DBlob> = None;
        let entry = c"main";
        let target = c"cs_5_0";
        // SAFETY: `source` bytes and static NUL-terminated entry/target strings remain valid
        // for the duration of `D3DCompile`.
        let res = unsafe {
            D3DCompile(
                source.as_ptr().cast::<c_void>(),
                source.len(),
                PCSTR::null(),
                None,
                None,
                PCSTR(entry.as_ptr().cast::<u8>()),
                PCSTR(target.as_ptr().cast::<u8>()),
                0,
                0,
                &raw mut blob,
                Some(&raw mut err),
            )
        };
        if let Err(e) = res {
            let msg = err.map_or_else(
                || e.to_string(),
                |b| {
                    // SAFETY: D3D error blobs contain ASCII bytes of `GetBufferSize()` length.
                    let slice = unsafe {
                        std::slice::from_raw_parts(
                            b.GetBufferPointer().cast::<u8>(),
                            b.GetBufferSize(),
                        )
                    };
                    String::from_utf8_lossy(slice).into_owned()
                },
            );
            return Err(format!("HLSL compile failed: {msg}"));
        }
        let blob = blob.ok_or_else(|| "D3DCompile returned no bytecode".to_owned())?;
        // SAFETY: `blob` is a valid compiled DXBC buffer of `GetBufferSize()` bytes.
        let bytes = unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
                .to_vec()
        };
        Ok(bytes)
    }

    fn create_immutable_structured<T: Copy>(
        device: &ID3D11Device,
        data: &[T],
    ) -> Result<(ID3D11Buffer, ID3D11ShaderResourceView), String> {
        let count = data.len().max(1);
        let stride = size_of::<T>() as u32;
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: (count * size_of::<T>()) as u32,
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
            StructureByteStride: stride,
        };
        let fallback = [0u8; 64];
        let ptr = if data.is_empty() {
            fallback.as_ptr().cast::<c_void>()
        } else {
            data.as_ptr().cast::<c_void>()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: ptr,
            SysMemPitch: 0,
            SysMemSlicePitch: 0,
        };
        let mut buf = None;
        // SAFETY: `desc` and `init` point to valid memory of at least `ByteWidth` bytes.
        unsafe { device.CreateBuffer(&raw const desc, Some(&raw const init), Some(&raw mut buf)) }
            .map_err(|e| format!("CreateBuffer immutable: {e}"))?;
        let buf = buf.ok_or_else(|| "CreateBuffer returned None".to_owned())?;
        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_BUFFER,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D11_BUFFER_SRV {
                    Anonymous1: D3D11_BUFFER_SRV_0 { FirstElement: 0 },
                    Anonymous2: D3D11_BUFFER_SRV_1 {
                        NumElements: count as u32,
                    },
                },
            },
        };
        let mut srv = None;
        // SAFETY: `buf` is a valid structured buffer matching `srv_desc`.
        unsafe {
            device.CreateShaderResourceView(&buf, Some(&raw const srv_desc), Some(&raw mut srv))
        }
        .map_err(|e| format!("CreateShaderResourceView: {e}"))?;
        let srv = srv.ok_or_else(|| "CreateShaderResourceView returned None".to_owned())?;
        Ok((buf, srv))
    }

    struct DynamicSrv {
        buf: ID3D11Buffer,
        srv: ID3D11ShaderResourceView,
        capacity: usize,
        stride: usize,
    }

    impl DynamicSrv {
        fn ensure(&mut self, device: &ID3D11Device, needed: usize) -> Result<(), String> {
            if needed <= self.capacity {
                return Ok(());
            }
            let cap = needed.next_power_of_two().max(64);
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: (cap * self.stride) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: self.stride as u32,
            };
            let mut buf = None;
            // SAFETY: `desc` describes a valid dynamic structured buffer.
            unsafe { device.CreateBuffer(&raw const desc, None, Some(&raw mut buf)) }
                .map_err(|e| format!("CreateBuffer dynamic: {e}"))?;
            let buf = buf.ok_or_else(|| "CreateBuffer dynamic returned None".to_owned())?;
            let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_BUFFER,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D11_BUFFER_SRV {
                        Anonymous1: D3D11_BUFFER_SRV_0 { FirstElement: 0 },
                        Anonymous2: D3D11_BUFFER_SRV_1 {
                            NumElements: cap as u32,
                        },
                    },
                },
            };
            let mut srv = None;
            // SAFETY: `buf` is a valid structured buffer matching `srv_desc`.
            unsafe {
                device.CreateShaderResourceView(&buf, Some(&raw const srv_desc), Some(&raw mut srv))
            }
            .map_err(|e| format!("CreateSRV dynamic: {e}"))?;
            self.buf = buf;
            self.srv = srv.ok_or_else(|| "CreateSRV dynamic returned None".to_owned())?;
            self.capacity = cap;
            Ok(())
        }

        fn new(device: &ID3D11Device, initial: usize, stride: usize) -> Result<Self, String> {
            let cap = initial.max(64);
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: (cap * stride) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: stride as u32,
            };
            let mut buf = None;
            // SAFETY: `desc` describes a valid dynamic structured buffer.
            unsafe { device.CreateBuffer(&raw const desc, None, Some(&raw mut buf)) }
                .map_err(|e| format!("CreateBuffer dynamic: {e}"))?;
            let buf = buf.ok_or_else(|| "CreateBuffer dynamic returned None".to_owned())?;
            let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_BUFFER,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D11_BUFFER_SRV {
                        Anonymous1: D3D11_BUFFER_SRV_0 { FirstElement: 0 },
                        Anonymous2: D3D11_BUFFER_SRV_1 {
                            NumElements: cap as u32,
                        },
                    },
                },
            };
            let mut srv = None;
            // SAFETY: `buf` is a valid structured buffer matching `srv_desc`.
            unsafe {
                device.CreateShaderResourceView(&buf, Some(&raw const srv_desc), Some(&raw mut srv))
            }
            .map_err(|e| format!("CreateSRV dynamic: {e}"))?;
            Ok(Self {
                buf,
                srv: srv.ok_or_else(|| "CreateSRV dynamic returned None".to_owned())?,
                capacity: cap,
                stride,
            })
        }

        fn upload<T: Copy>(
            &mut self,
            device: &ID3D11Device,
            ctx: &ID3D11DeviceContext,
            data: &[T],
        ) -> Result<(), String> {
            debug_assert_eq!(
                size_of::<T>(),
                self.stride,
                "buffer element stride matches T"
            );
            self.ensure(device, data.len())?;
            if data.is_empty() {
                return Ok(());
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: `self.buf` is a dynamic buffer mapped with `WRITE_DISCARD`; we copy
            // `data.len()` elements (guaranteed <= `self.capacity`) and immediately unmap.
            unsafe {
                ctx.Map(
                    &self.buf,
                    0,
                    D3D11_MAP_WRITE_DISCARD,
                    0,
                    Some(&raw mut mapped),
                )
                .map_err(|e| format!("Map dynamic: {e}"))?;
                std::ptr::copy_nonoverlapping(
                    data.as_ptr().cast::<u8>(),
                    mapped.pData.cast::<u8>(),
                    std::mem::size_of_val(data),
                );
                ctx.Unmap(&self.buf, 0);
            }
            Ok(())
        }
    }

    struct OutputBuf {
        gpu: ID3D11Buffer,
        uav: ID3D11UnorderedAccessView,
        staging: ID3D11Buffer,
        capacity: usize,
    }

    impl OutputBuf {
        fn create(device: &ID3D11Device, cap: usize) -> Result<Self, String> {
            let cap = cap.max(64);
            let byte_width = (cap * size_of::<f32>()) as u32;
            let gpu_desc = D3D11_BUFFER_DESC {
                ByteWidth: byte_width,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: size_of::<f32>() as u32,
            };
            let mut gpu = None;
            // SAFETY: `gpu_desc` describes a valid UAV structured buffer.
            unsafe { device.CreateBuffer(&raw const gpu_desc, None, Some(&raw mut gpu)) }
                .map_err(|e| format!("CreateBuffer uav: {e}"))?;
            let gpu = gpu.ok_or_else(|| "CreateBuffer uav returned None".to_owned())?;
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
            // SAFETY: `gpu` is a valid structured buffer matching `uav_desc`.
            unsafe {
                device.CreateUnorderedAccessView(
                    &gpu,
                    Some(&raw const uav_desc),
                    Some(&raw mut uav),
                )
            }
            .map_err(|e| format!("CreateUAV: {e}"))?;
            let staging_desc = D3D11_BUFFER_DESC {
                ByteWidth: byte_width,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut staging = None;
            // SAFETY: `staging_desc` describes a valid CPU-readable staging buffer.
            unsafe { device.CreateBuffer(&raw const staging_desc, None, Some(&raw mut staging)) }
                .map_err(|e| format!("CreateBuffer staging: {e}"))?;
            Ok(Self {
                gpu,
                uav: uav.ok_or_else(|| "CreateUAV returned None".to_owned())?,
                staging: staging.ok_or_else(|| "CreateBuffer staging returned None".to_owned())?,
                capacity: cap,
            })
        }

        fn ensure(&mut self, device: &ID3D11Device, needed: usize) -> Result<(), String> {
            if needed <= self.capacity {
                return Ok(());
            }
            *self = Self::create(device, needed.next_power_of_two())?;
            Ok(())
        }

        fn readback(&self, ctx: &ID3D11DeviceContext, count: usize) -> Result<Vec<f32>, String> {
            let mut out = vec![0.0f32; count];
            if count == 0 {
                return Ok(out);
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: `gpu` and `staging` have identical sizes >= `count * 4` bytes;
            // we copy, map for read, copy out, and unmap before returning.
            unsafe {
                ctx.CopyResource(&self.staging, &self.gpu);
                ctx.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))
                    .map_err(|e| format!("Map staging read: {e}"))?;
                std::ptr::copy_nonoverlapping(mapped.pData.cast::<f32>(), out.as_mut_ptr(), count);
                ctx.Unmap(&self.staging, 0);
            }
            Ok(out)
        }
    }

    struct ComputeState {
        ctx: ID3D11DeviceContext,
        coarse_cs: ID3D11ComputeShader,
        fine_cs: ID3D11ComputeShader,
        coarse_cb: ID3D11Buffer,
        fine_cb: ID3D11Buffer,
        x_rgb: DynamicSrv,
        x_px: DynamicSrv,
        samples_rgba: DynamicSrv,
        jobs: DynamicSrv,
        output: OutputBuf,
    }

    struct ComputeHub {
        device: SendSync<ID3D11Device>,
        state: Mutex<SendSync<ComputeState>>,
    }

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

    fn upload_cb<T: Copy>(
        ctx: &ID3D11DeviceContext,
        cb: &ID3D11Buffer,
        val: &T,
    ) -> Result<(), String> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `cb` is a dynamic constant buffer at least `size_of::<T>()` bytes wide.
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

    fn init_hub() -> Option<ComputeHub> {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut level = D3D_FEATURE_LEVEL::default();
        let mut ctx = None;
        // SAFETY: All output pointers are valid local variables.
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
            .ok()?;
        }
        if level.0 < D3D_FEATURE_LEVEL_11_0.0 {
            return None;
        }
        let device = device?;
        let ctx = ctx?;
        let coarse_bc = compile_cs(COARSE_HLSL).ok()?;
        let fine_bc = compile_cs(FINE_HLSL).ok()?;
        let mut coarse_cs = None;
        let mut fine_cs = None;
        // SAFETY: `coarse_bc` and `fine_bc` are valid DXBC shaders compiled for `cs_5_0`.
        unsafe {
            device
                .CreateComputeShader(&coarse_bc, None, Some(&raw mut coarse_cs))
                .ok()?;
            device
                .CreateComputeShader(&fine_bc, None, Some(&raw mut fine_cs))
                .ok()?;
        }
        let state = ComputeState {
            ctx,
            coarse_cs: coarse_cs?,
            fine_cs: fine_cs?,
            coarse_cb: create_cbuffer(&device, 16).ok()?,
            fine_cb: create_cbuffer(&device, 16).ok()?,
            x_rgb: DynamicSrv::new(&device, 32 * 855, size_of::<f32>()).ok()?,
            x_px: DynamicSrv::new(&device, 32 * 285, size_of::<[f32; 2]>()).ok()?,
            samples_rgba: DynamicSrv::new(&device, 32 * 77 * 62, size_of::<u32>()).ok()?,
            jobs: DynamicSrv::new(&device, 8192, size_of::<[u32; 4]>()).ok()?,
            output: OutputBuf::create(&device, 32 * 1024).ok()?,
        };
        Some(ComputeHub {
            device: SendSync(device),
            state: Mutex::new(SendSync(state)),
        })
    }

    fn hub() -> Option<&'static ComputeHub> {
        static HUB: OnceLock<Option<ComputeHub>> = OnceLock::new();
        HUB.get_or_init(init_hub).as_ref()
    }

    pub fn available() -> bool {
        hub().is_some()
    }

    /// Immutable GPU buffers holding one `IconBank`'s shared coarse and fine pixel data.
    pub struct GpuBank {
        coarse_pixels: u32,
        // Keep buffers alive for the lifetime of their SRVs.
        _buffers: SendSync<Vec<ID3D11Buffer>>,
        coarse_rgba_srv: SendSync<ID3D11ShaderResourceView>,
        fine_bounds_srv: SendSync<ID3D11ShaderResourceView>,
        fine_rgba_srv: SendSync<ID3D11ShaderResourceView>,
    }

    /// Small per-mask GPU metadata buffers attached to a shared `GpuBank`.
    pub struct GpuMask {
        num_templates: u32,
        mask_bit: u32,
        mask_words: u32,
        _buffers: SendSync<Vec<ID3D11Buffer>>,
        coarse_mask_srv: SendSync<ID3D11ShaderResourceView>,
        coarse_meta_srv: SendSync<ID3D11ShaderResourceView>,
        fine_meta_srv: SendSync<ID3D11ShaderResourceView>,
    }

    impl GpuMask {
        pub fn upload(spec: &super::MaskUpload<'_>) -> Option<Self> {
            let hub = hub()?;
            let dev = &hub.device.0;
            let (b0, s0) = create_immutable_structured(dev, spec.coarse_mask_bits).ok()?;
            let (b1, s1) = create_immutable_structured(dev, spec.coarse_meta).ok()?;
            let (b2, s2) = create_immutable_structured(dev, spec.fine_meta).ok()?;
            Some(Self {
                num_templates: spec.num_templates as u32,
                mask_bit: spec.mask_bit,
                mask_words: spec.mask_words as u32,
                _buffers: SendSync(vec![b0, b1, b2]),
                coarse_mask_srv: SendSync(s0),
                coarse_meta_srv: SendSync(s1),
                fine_meta_srv: SendSync(s2),
            })
        }
    }

    impl GpuBank {
        pub fn upload(spec: &super::BankUpload<'_>) -> Option<Self> {
            let _ = spec.num_templates;
            let hub = hub()?;
            let dev = &hub.device.0;
            let (b0, s0) = create_immutable_structured(dev, spec.coarse_rgba).ok()?;
            let (b1, s1) = create_immutable_structured(dev, spec.fine_bounds).ok()?;
            let (b2, s2) = create_immutable_structured(dev, spec.fine_rgba).ok()?;
            {
                let guard = hub.state.lock().unwrap_or_else(PoisonError::into_inner);
                // SAFETY: Holding `hub.state` serializes `Flush` and `Trim` with immediate context
                // dispatches on the shared device, releasing transient upload staging memory safely.
                unsafe {
                    guard.0.ctx.Flush();
                    if let Ok(dxgi) = dev.cast::<IDXGIDevice3>() {
                        dxgi.Trim();
                    }
                }
            }
            Some(Self {
                coarse_pixels: spec.coarse_pixels as u32,
                _buffers: SendSync(vec![b0, b1, b2]),
                coarse_rgba_srv: SendSync(s0),
                fine_bounds_srv: SendSync(s1),
                fine_rgba_srv: SendSync(s2),
            })
        }

        /// Computes coarse NCC scores `[num_cards * mask.num_templates]` on GPU.
        pub fn score_coarse(
            &self,
            mask: &GpuMask,
            num_cards: usize,
            x_rgb: &[f32],
            x_px: &[[f32; 2]],
        ) -> Result<Vec<f32>, String> {
            let hub = hub().ok_or_else(|| "GPU unavailable".to_owned())?;
            let dev = &hub.device.0;
            let mut guard = hub.state.lock().unwrap_or_else(PoisonError::into_inner);
            let st = &mut guard.0;
            let total = num_cards * mask.num_templates as usize;
            st.x_rgb.upload(dev, &st.ctx, x_rgb)?;
            st.x_px.upload(dev, &st.ctx, x_px)?;
            st.output.ensure(dev, total)?;
            let params: [u32; 4] = [
                mask.num_templates,
                num_cards as u32,
                self.coarse_pixels,
                mask.mask_words,
            ];
            upload_cb(&st.ctx, &st.coarse_cb, &params)?;
            let srvs = [
                Some(self.coarse_rgba_srv.0.clone()),
                Some(mask.coarse_mask_srv.0.clone()),
                Some(mask.coarse_meta_srv.0.clone()),
                Some(st.x_rgb.srv.clone()),
                Some(st.x_px.srv.clone()),
            ];
            let uavs = [Some(st.output.uav.clone())];
            let cbs = [Some(st.coarse_cb.clone())];
            let clear_srvs: [Option<ID3D11ShaderResourceView>; 5] = [None, None, None, None, None];
            let clear_uavs: [Option<ID3D11UnorderedAccessView>; 1] = [None];
            // SAFETY: All bound shader resources, constant buffer, and UAV match `COARSE_HLSL`
            // slots and have capacity >= dispatched bounds.
            unsafe {
                st.ctx.CSSetShader(&st.coarse_cs, None);
                st.ctx.CSSetConstantBuffers(0, Some(&cbs));
                st.ctx.CSSetShaderResources(0, Some(&srvs));
                st.ctx
                    .CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);
                st.ctx
                    .Dispatch(mask.num_templates.div_ceil(64), num_cards as u32, 1);
                st.ctx.CSSetShaderResources(0, Some(&clear_srvs));
                st.ctx
                    .CSSetUnorderedAccessViews(0, 1, Some(clear_uavs.as_ptr()), None);
            }
            st.output.readback(&st.ctx, total)
        }

        /// Computes fine NCC scores for `jobs` (`[sample_idx, tpl_idx, ox, oy]`) on GPU.
        pub fn score_fine(
            &self,
            mask: &GpuMask,
            (sample_w, sample_h): (u32, u32),
            samples_rgba: &[u32],
            jobs: &[[u32; 4]],
        ) -> Result<Vec<f32>, String> {
            if jobs.is_empty() {
                return Ok(Vec::new());
            }
            let hub = hub().ok_or_else(|| "GPU unavailable".to_owned())?;
            let dev = &hub.device.0;
            let mut guard = hub.state.lock().unwrap_or_else(PoisonError::into_inner);
            let st = &mut guard.0;
            st.samples_rgba.upload(dev, &st.ctx, samples_rgba)?;
            st.jobs.upload(dev, &st.ctx, jobs)?;
            st.output.ensure(dev, jobs.len())?;
            let params: [u32; 4] = [jobs.len() as u32, mask.mask_bit, sample_w, sample_h];
            upload_cb(&st.ctx, &st.fine_cb, &params)?;
            let srvs = [
                Some(self.fine_rgba_srv.0.clone()),
                Some(mask.fine_meta_srv.0.clone()),
                Some(st.samples_rgba.srv.clone()),
                Some(st.jobs.srv.clone()),
                Some(self.fine_bounds_srv.0.clone()),
            ];
            let uavs = [Some(st.output.uav.clone())];
            let cbs = [Some(st.fine_cb.clone())];
            let clear_srvs: [Option<ID3D11ShaderResourceView>; 5] = [None, None, None, None, None];
            let clear_uavs: [Option<ID3D11UnorderedAccessView>; 1] = [None];
            // SAFETY: All bound shader resources, constant buffer, and UAV match `FINE_HLSL`
            // slots and have capacity >= dispatched bounds.
            unsafe {
                st.ctx.CSSetShader(&st.fine_cs, None);
                st.ctx.CSSetConstantBuffers(0, Some(&cbs));
                st.ctx.CSSetShaderResources(0, Some(&srvs));
                st.ctx
                    .CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);
                st.ctx.Dispatch(jobs.len() as u32, 1, 1);
                st.ctx.CSSetShaderResources(0, Some(&clear_srvs));
                st.ctx
                    .CSSetUnorderedAccessViews(0, 1, Some(clear_uavs.as_ptr()), None);
            }
            st.output.readback(&st.ctx, jobs.len())
        }
    }
}

#[cfg(not(windows))]
mod d3d11 {
    pub struct GpuBank;
    pub struct GpuMask;

    pub fn available() -> bool {
        false
    }

    impl GpuMask {
        pub fn upload(_spec: &super::MaskUpload<'_>) -> Option<Self> {
            None
        }
    }

    impl GpuBank {
        pub fn upload(_spec: &super::BankUpload<'_>) -> Option<Self> {
            None
        }

        pub fn score_coarse(
            &self,
            _mask: &GpuMask,
            _num_cards: usize,
            _x_rgb: &[f32],
            _x_px: &[[f32; 2]],
        ) -> Result<Vec<f32>, String> {
            Err("GPU unavailable".to_owned())
        }

        pub fn score_fine(
            &self,
            _mask: &GpuMask,
            _sample_size: (u32, u32),
            _samples_rgba: &[u32],
            _jobs: &[[u32; 4]],
        ) -> Result<Vec<f32>, String> {
            Err("GPU unavailable".to_owned())
        }
    }
}

#[cfg(windows)]
pub(crate) use d3d11::compile_cs;
pub(crate) use d3d11::{GpuBank, GpuMask};

/// Whether a hardware GPU compute backend is available on this machine.
pub fn available() -> bool {
    d3d11::available()
}
