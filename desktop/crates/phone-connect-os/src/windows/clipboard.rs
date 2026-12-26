use async_trait::async_trait;
use phone_connect_core::error::{CoreError, CoreResult};
use phone_connect_core::os::ClipboardBackend;
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

const CF_UNICODETEXT: u32 = 13;

#[derive(Debug, Default)]
pub struct WindowsClipboardBackend;

impl WindowsClipboardBackend {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl ClipboardBackend for WindowsClipboardBackend {
    async fn get_text(&self) -> CoreResult<Option<String>> {
        tokio::task::spawn_blocking(|| unsafe {
            if OpenClipboard(None).is_err() {
                return Err(CoreError::OsBackend("OpenClipboard failed".into()));
            }
            let result = (|| {
                let handle = GetClipboardData(CF_UNICODETEXT)
                    .map_err(|e| CoreError::OsBackend(format!("GetClipboardData failed: {e}")))?;
                let hglobal = HGLOBAL(handle.0);
                let ptr = GlobalLock(hglobal) as *const u16;
                if ptr.is_null() {
                    return Ok(None);
                }
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let text = String::from_utf16_lossy(slice);
                let _ = GlobalUnlock(hglobal);
                if text.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(text))
                }
            })();
            let _ = CloseClipboard();
            result
        })
        .await
        .map_err(|e| CoreError::OsBackend(e.to_string()))?
    }

    async fn set_text(&self, text: &str) -> CoreResult<()> {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        tokio::task::spawn_blocking(move || unsafe {
            if OpenClipboard(None).is_err() {
                return Err(CoreError::OsBackend("OpenClipboard failed".into()));
            }
            let result = (|| {
                EmptyClipboard()
                    .map_err(|e| CoreError::OsBackend(format!("EmptyClipboard failed: {e}")))?;
                let byte_len = wide.len() * std::mem::size_of::<u16>();
                let hglobal = GlobalAlloc(GMEM_MOVEABLE, byte_len)
                    .map_err(|e| CoreError::OsBackend(format!("GlobalAlloc failed: {e}")))?;
                let ptr = GlobalLock(hglobal) as *mut u16;
                if ptr.is_null() {
                    return Err(CoreError::OsBackend("GlobalLock returned null".into()));
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                let _ = GlobalUnlock(hglobal);
                SetClipboardData(CF_UNICODETEXT, HANDLE(hglobal.0))
                    .map_err(|e| CoreError::OsBackend(format!("SetClipboardData failed: {e}")))?;
                Ok(())
            })();
            let _ = CloseClipboard();
            result
        })
        .await
        .map_err(|e| CoreError::OsBackend(e.to_string()))?
    }
}
