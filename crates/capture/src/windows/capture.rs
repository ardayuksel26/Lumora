//! Windows.Graphics.Capture + D3D11 staging readback.

use super::*;
use super::session::Msg;

/// Finds the DXGI adapter whose output is the given monitor.
fn adapter_for_monitor(hmon: HMONITOR) -> Option<IDXGIAdapter1> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut ai = 0;
        while let Ok(adapter) = factory.EnumAdapters1(ai) {
            ai += 1;
            let mut oi = 0;
            while let Ok(output) = adapter.EnumOutputs(oi) {
                oi += 1;
                if let Ok(desc) = output.GetDesc()
                    && desc.Monitor == hmon {
                        return Some(adapter);
                    }
            }
        }
        None
    }
}

pub(super) struct Capture {
    ctx: ID3D11DeviceContext,
    device: ID3D11Device,
    winrt_device: IDirect3DDevice,
    item: GraphicsCaptureItem,
    pub(super) pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    pool_size: SizeInt32,
    frame_token: i64,
    closed_token: i64,
    staging: Option<Staging>,
}

struct Staging {
    tex: ID3D11Texture2D,
    w: u32,
    h: u32,
}

pub(super) fn create_capture(
    target: CaptureTarget,
    tx: Sender<Msg>,
    pending: Arc<AtomicBool>,
) -> Result<Capture> {
    unsafe {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            bail!("Windows.Graphics.Capture bu sistemde desteklenmiyor");
        }
        let interop = ::windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = match target {
            CaptureTarget::Window(id) => interop
                .CreateForWindow(hwnd_from_u64(id))
                .context("pencere yakalama öğesi oluşturulamadı")?,
            CaptureTarget::Monitor(id) => interop
                .CreateForMonitor(hmon_from_u64(id))
                .context("monitör yakalama öğesi oluşturulamadı")?,
        };
        let size = item.Size()?;

        let mut device: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        // On hybrid-GPU laptops, capture on the adapter that drives the monitor
        // (avoids cross-adapter copies); fall back to the default adapter.
        let hmon = match target {
            CaptureTarget::Monitor(id) => hmon_from_u64(id),
            CaptureTarget::Window(id) => MonitorFromWindow(hwnd_from_u64(id), MONITOR_DEFAULTTONEAREST),
        };
        let adapter: Option<IDXGIAdapter> = adapter_for_monitor(hmon).and_then(|a| a.cast().ok());
        D3D11CreateDevice(
            adapter.as_ref(),
            if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE },
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )
        .context("D3D11 aygıtı oluşturulamadı")?;
        let device = device.ok_or_else(|| anyhow!("D3D11 aygıtı yok"))?;
        let ctx = ctx.ok_or_else(|| anyhow!("D3D11 bağlamı yok"))?;
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let dxgi: IDXGIDevice = device.cast()?;
        let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?;
        let winrt_device: IDirect3DDevice = inspectable.cast()?;

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            3,
            size,
        )?;
        let tx_frame = tx.clone();
        let frame_token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            if !pending.swap(true, Ordering::AcqRel) {
                let _ = tx_frame.send(Msg::Frame);
            }
            Ok(())
        }))?;
        let closed_token = item.Closed(&TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(
            move |_, _| {
                let _ = tx.send(Msg::Closed);
                Ok(())
            },
        ))?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(true);
        let _ = session.SetIsBorderRequired(false); // Win11+; ignored elsewhere
        session.StartCapture()?;
        Ok(Capture {
            ctx,
            device,
            winrt_device,
            item,
            pool,
            session,
            pool_size: size,
            frame_token,
            closed_token,
            staging: None,
        })
    }
}

impl Capture {
    fn ensure_staging(&mut self, w: u32, h: u32) -> Result<()> {
        if matches!(&self.staging, Some(s) if s.w == w && s.h == h) {
            return Ok(());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: ::windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex))? };
        self.staging = Some(Staging { tex: tex.ok_or_else(|| anyhow!("staging texture yok"))?, w, h });
        Ok(())
    }

    /// Copies the frame into the staging texture (GPU side) and reads it back.
    pub(super) fn grab(&mut self, frame: &Direct3D11CaptureFrame, ts_us: u64) -> Result<Option<CapturedFrame>> {
        let content = frame.ContentSize()?;
        if content.Width <= 0 || content.Height <= 0 {
            return Ok(None);
        }
        if content.Width != self.pool_size.Width || content.Height != self.pool_size.Height {
            self.pool.Recreate(
                &self.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                3,
                content,
            )?;
            self.pool_size = content;
        }
        let surface: IDirect3DSurface = frame.Surface()?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        let tex: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        let w = (content.Width as u32).min(desc.Width);
        let h = (content.Height as u32).min(desc.Height);
        if w == 0 || h == 0 {
            return Ok(None);
        }
        self.ensure_staging(w, h)?;
        let st = self.staging.as_ref().expect("staging");
        let bx = D3D11_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
        unsafe { self.ctx.CopySubresourceRegion(&st.tex, 0, 0, 0, 0, &tex, 0, Some(&bx)) };
        self.read_staging(ts_us)
    }

    pub(super) fn read_staging(&self, ts_us: u64) -> Result<Option<CapturedFrame>> {
        let Some(st) = self.staging.as_ref() else { return Ok(None) };
        let row = st.w as usize * 4;
        let mut data: Vec<u8> = Vec::with_capacity(row * st.h as usize);
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&st.tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            if pitch == row {
                data.extend_from_slice(std::slice::from_raw_parts(base, row * st.h as usize));
            } else {
                for y in 0..st.h as usize {
                    data.extend_from_slice(std::slice::from_raw_parts(base.add(y * pitch), row));
                }
            }
            self.ctx.Unmap(&st.tex, 0);
        }
        Ok(Some(CapturedFrame { width: st.w, height: st.h, stride: row as u32, data, timestamp_us: ts_us }))
    }

    pub(super) fn shutdown(self) {
        let _ = self.pool.RemoveFrameArrived(self.frame_token);
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
