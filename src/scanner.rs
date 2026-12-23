use crate::error::AppError;
use crate::settings::{ScanColorMode, ScanDpi};
use image::DynamicImage;
use std::sync::{Arc, Mutex};
use windows::core::{implement, Interface, BSTR, GUID, HRESULT};
use windows::Win32::Devices::ImageAcquisition::{
    IEnumWIA_DEV_INFO, IEnumWiaItem2, IWiaDevMgr2, IWiaItem2, IWiaPropertyStorage, IWiaTransfer,
    IWiaTransferCallback, IWiaTransferCallback_Impl, WiaDevMgr2, WiaImgFmt_BMP, WiaTransferParams,
    WIA_CATEGORY_FLATBED, WIA_DATA_COLOR, WIA_DATA_GRAYSCALE, WIA_DEVINFO_ENUM_LOCAL,
    WIA_DIP_DEV_DESC, WIA_DIP_DEV_ID, WIA_DIP_DEV_NAME, WIA_DIP_DEV_TYPE, WIA_IPA_DATATYPE,
    WIA_IPA_FORMAT, WIA_IPA_ITEM_CATEGORY, WIA_IPA_ITEM_NAME, WIA_IPS_XRES, WIA_IPS_YRES,
    WIA_TRANSFER_MSG_END_OF_STREAM, WIA_TRANSFER_MSG_STATUS,
};
use windows::Win32::Foundation::{HGLOBAL, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, PropVariantClear, PROPSPEC, PROPSPEC_0, PROPVARIANT, PRSPEC_PROPID,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IStream, CLSCTX_LOCAL_SERVER,
    COINIT_MULTITHREADED, STREAM_SEEK_SET,
};
use windows::Win32::System::Variant::{VT_BSTR, VT_CLSID, VT_I4, VT_LPWSTR, VT_UI4};

/// STI device type constant for scanners (`StiDeviceTypeScanner = 1`).
const STI_DEVICE_TYPE_SCANNER: i32 = 1;

const WIA_ERROR_PAPER_EMPTY: i32 = 0x8021_0003_u32 as i32;
const WIA_ERROR_OFFLINE: i32 = 0x8021_0005_u32 as i32;
const WIA_ERROR_BUSY: i32 = 0x8021_0006_u32 as i32;
const WIA_ERROR_WARMING_UP: i32 = 0x8021_0007_u32 as i32;
const WIA_ERROR_COVER_OPEN: i32 = 0x8021_0016_u32 as i32;

/// Information about an available WIA scanner device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannerDevice {
    pub id: String,
    pub name: String,
    pub description: String,
}

impl ScannerDevice {
    /// Display label for UI dropdowns.
    pub fn display_name(&self) -> String {
        if self.name.is_empty() {
            self.description.clone()
        } else {
            self.name.clone()
        }
    }

    /// Returns true if this looks like a Canon device.
    pub fn is_canon(&self) -> bool {
        self.name.to_ascii_lowercase().contains("canon")
            || self.description.to_ascii_lowercase().contains("canon")
    }
}

/// Parameters for a single flatbed scan job.
#[derive(Debug, Clone)]
pub struct ScanRequest {
    pub scanner_id: String,
    pub dpi: ScanDpi,
    pub color_mode: ScanColorMode,
}

/// Result of a completed flatbed scan.
pub struct ScanResult {
    pub image: DynamicImage,
    pub dpi: u32,
}

/// RAII guard for COM initialization on a worker thread.
pub(crate) struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    pub(crate) fn init() -> Result<Self, AppError> {
        // SAFETY: Standard per-thread COM initialization.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(AppError::Wia(format!(
                "Failed to initialize COM (HRESULT 0x{:08X})",
                hr.0 as u32
            )))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches a successful CoInitializeEx on the same thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Enumerates all local WIA scanner devices.
pub fn list_scanners() -> Result<Vec<ScannerDevice>, AppError> {
    let _com = ComGuard::init()?;

    // SAFETY: CoCreateInstance for WiaDevMgr2 is standard WIA 2.0 entry point.
    let dev_mgr: IWiaDevMgr2 = unsafe { CoCreateInstance(&WiaDevMgr2, None, CLSCTX_LOCAL_SERVER) }
        .map_err(|e| AppError::Wia(format!("Could not start WIA service: {e}")))?;

    // SAFETY: EnumDeviceInfo returns a COM enumerator for local WIA devices.
    let enum_info: IEnumWIA_DEV_INFO =
        unsafe { dev_mgr.EnumDeviceInfo(WIA_DEVINFO_ENUM_LOCAL as i32) }
            .map_err(|e| AppError::Wia(format!("Failed to enumerate WIA devices: {e}")))?;

    let mut scanners = Vec::new();

    loop {
        let mut props_buf: [Option<IWiaPropertyStorage>; 1] = [None];
        let mut fetched: u32 = 0;

        // SAFETY: Standard COM Next() call requesting 1 element.
        let hr = unsafe { enum_info.Next(1, props_buf.as_mut_ptr(), &mut fetched) };
        if hr.is_err() || fetched == 0 {
            break;
        }

        if let Some(prop_storage) = props_buf[0].take() {
            if let Some(device) = read_scanner_info(&prop_storage)? {
                scanners.push(device);
            }
        }
    }

    // Sort Canon devices first, then alphabetically by display name.
    scanners.sort_by(|a, b| {
        b.is_canon()
            .cmp(&a.is_canon())
            .then_with(|| a.display_name().cmp(&b.display_name()))
    });

    Ok(scanners)
}

/// Picks the best default scanner index (saved ID first, then Canon, then first available).
pub fn pick_default_scanner_index(
    scanners: &[ScannerDevice],
    saved_id: Option<&str>,
) -> Option<usize> {
    if scanners.is_empty() {
        return None;
    }
    if let Some(id) = saved_id {
        if let Some(idx) = scanners.iter().position(|s| s.id == id) {
            return Some(idx);
        }
    }
    scanners
        .iter()
        .position(ScannerDevice::is_canon)
        .or(Some(0))
}

/// Scans a single page from the selected scanner's flatbed glass.
pub fn scan_flatbed<F>(req: &ScanRequest, mut on_progress: F) -> Result<ScanResult, AppError>
where
    F: FnMut(f32, &str) + Send + 'static,
{
    let _com = ComGuard::init()?;

    on_progress(0.05, "Connecting to scanner...");

    // SAFETY: Standard WIA 2.0 device manager creation.
    let dev_mgr: IWiaDevMgr2 = unsafe { CoCreateInstance(&WiaDevMgr2, None, CLSCTX_LOCAL_SERVER) }
        .map_err(|e| AppError::Wia(format!("Could not start WIA service: {e}")))?;

    let device_id = BSTR::from(&req.scanner_id);
    // SAFETY: CreateDevice opens the WIA root item for the given device ID.
    let root_item: IWiaItem2 = unsafe { dev_mgr.CreateDevice(0, &device_id) }
        .map_err(|e| map_wia_error(e.code(), &e.to_string()))?;

    let flatbed = find_flatbed_item(&root_item)?;
    configure_scan_properties(&flatbed, req.dpi.as_u32(), req.color_mode)?;

    on_progress(0.15, "Warming up and scanning page...");

    let transfer: IWiaTransfer = flatbed
        .cast()
        .map_err(|e| AppError::Wia(format!("Scanner does not support WIA transfer: {e}")))?;

    // COM is initialized with COINIT_MULTITHREADED, so this stream is only accessed on the MTA.
    #[allow(clippy::arc_with_non_send_sync)]
    let stream_slot = Arc::new(Mutex::new(None));
    let callback_impl = TransferCallback {
        stream: Arc::clone(&stream_slot),
        on_progress: Mutex::new(Box::new(move |pct: f32, msg: &str| {
            on_progress(pct, msg);
        })),
    };
    let callback: IWiaTransferCallback = callback_impl.into();

    // SAFETY: Download transfers the scanned image stream through our IWiaTransferCallback.
    let download_res = unsafe { transfer.Download(0, &callback) };
    if let Err(e) = download_res {
        return Err(map_wia_error(e.code(), &e.to_string()));
    }

    let stream = stream_slot
        .lock()
        .map_err(|_| AppError::Wia("Internal scan stream lock failed.".to_owned()))?
        .take()
        .ok_or_else(|| AppError::Wia("Scanner did not produce an image stream.".to_owned()))?;

    let bytes = read_all_stream_bytes(&stream)?;
    if bytes.is_empty() {
        return Err(AppError::Wia("Scanner returned an empty image.".to_owned()));
    }

    let image = decode_wia_image(bytes)?;

    Ok(ScanResult {
        image,
        dpi: req.dpi.as_u32(),
    })
}

fn decode_wia_image(mut bytes: Vec<u8>) -> Result<DynamicImage, AppError> {
    if let Ok(img) = image::load_from_memory(&bytes) {
        return Ok(img);
    }

    // Some WIA drivers (including Canon) omit 1-3 trailing padding bytes on the final BMP scanline
    // or report a slightly larger bfSize, causing `failed to fill whole buffer`.
    if bytes.len() >= 54 && &bytes[0..2] == b"BM" {
        let bf_size = u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]) as usize;
        if bf_size > bytes.len() && bf_size - bytes.len() <= 64 * 1024 {
            bytes.resize(bf_size, 0);
            if let Ok(img) = image::load_from_memory(&bytes) {
                return Ok(img);
            }
        }

        // Also check DIB width/height/bpp in BITMAPINFOHEADER and pad up to exact pixel buffer size.
        let bf_off_bits = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]) as usize;
        let width = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs()
            as usize;
        let height = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs()
            as usize;
        let bpp = u16::from_le_bytes([bytes[28], bytes[29]]) as usize;
        if width > 0 && height > 0 && (bpp == 8 || bpp == 24 || bpp == 32) {
            let row_stride = (width * bpp).div_ceil(32) * 4;
            let expected_len = bf_off_bits.saturating_add(row_stride.saturating_mul(height));
            if expected_len > bytes.len() && expected_len - bytes.len() <= row_stride.max(4096) {
                bytes.resize(expected_len, 0);
            }
        }
    }

    image::load_from_memory(&bytes)
        .map_err(|e| AppError::Wia(format!("Could not decode scanned image: {e}")))
}

fn find_flatbed_item(root_item: &IWiaItem2) -> Result<IWiaItem2, AppError> {
    // SAFETY: EnumChildItems enumerates flatbed / feeder child items under root.
    let enum_items: IEnumWiaItem2 = unsafe { root_item.EnumChildItems(None) }
        .map_err(|e| AppError::Wia(format!("Failed to inspect scanner items: {e}")))?;

    let mut fallback: Option<IWiaItem2> = None;

    loop {
        let mut items: [Option<IWiaItem2>; 1] = [None];
        let mut fetched: u32 = 0;

        // SAFETY: Standard COM Next() call requesting 1 IWiaItem2.
        let hr = unsafe { enum_items.Next(1, items.as_mut_ptr(), &mut fetched) };
        if hr.is_err() || fetched == 0 {
            break;
        }

        let Some(item) = items[0].take() else {
            continue;
        };

        if fallback.is_none() {
            fallback = Some(item.clone());
        }

        if is_flatbed_item(&item) {
            return Ok(item);
        }
    }

    fallback.ok_or_else(|| {
        AppError::Wia("No flatbed scanning source was found on this device.".to_owned())
    })
}

fn is_flatbed_item(item: &IWiaItem2) -> bool {
    let Ok(props) = item.cast::<IWiaPropertyStorage>() else {
        return false;
    };

    let specs = [
        PROPSPEC {
            ulKind: PRSPEC_PROPID,
            Anonymous: PROPSPEC_0 {
                propid: WIA_IPA_ITEM_CATEGORY,
            },
        },
        PROPSPEC {
            ulKind: PRSPEC_PROPID,
            Anonymous: PROPSPEC_0 {
                propid: WIA_IPA_ITEM_NAME,
            },
        },
    ];
    let mut vars: [PROPVARIANT; 2] = Default::default();

    // SAFETY: ReadMultiple fills vars matching specs length (2).
    let ok = unsafe { props.ReadMultiple(specs.len() as u32, specs.as_ptr(), vars.as_mut_ptr()) }
        .is_ok();
    if !ok {
        clear_variants(&mut vars);
        return false;
    }

    let category_match = propvariant_to_guid(&vars[0])
        .map(|g| g == WIA_CATEGORY_FLATBED)
        .unwrap_or(false);
    let name_match = propvariant_to_string(&vars[1])
        .map(|n| n.to_ascii_lowercase().contains("flatbed"))
        .unwrap_or(false);

    clear_variants(&mut vars);
    category_match || name_match
}

fn configure_scan_properties(
    item: &IWiaItem2,
    dpi: u32,
    color_mode: ScanColorMode,
) -> Result<(), AppError> {
    let props: IWiaPropertyStorage = item
        .cast()
        .map_err(|e| AppError::Wia(format!("Cannot configure scanner properties: {e}")))?;

    let data_type = match color_mode {
        ScanColorMode::Color => WIA_DATA_COLOR as i32,
        ScanColorMode::Grayscale => WIA_DATA_GRAYSCALE as i32,
    };

    let specs = [
        PROPSPEC {
            ulKind: PRSPEC_PROPID,
            Anonymous: PROPSPEC_0 {
                propid: WIA_IPA_DATATYPE,
            },
        },
        PROPSPEC {
            ulKind: PRSPEC_PROPID,
            Anonymous: PROPSPEC_0 {
                propid: WIA_IPS_XRES,
            },
        },
        PROPSPEC {
            ulKind: PRSPEC_PROPID,
            Anonymous: PROPSPEC_0 {
                propid: WIA_IPS_YRES,
            },
        },
    ];

    let vars = [
        make_i4_propvariant(data_type),
        make_i4_propvariant(dpi as i32),
        make_i4_propvariant(dpi as i32),
    ];

    // SAFETY: WriteMultiple writes 3 integer properties; 6146 is standard WIA minimum propid.
    unsafe { props.WriteMultiple(specs.len() as u32, specs.as_ptr(), vars.as_ptr(), 2) }
        .map_err(|e| map_wia_error(e.code(), &format!("Failed to set scan DPI/colour: {e}")))?;

    // Best-effort request for BMP format; `image::load_from_memory` also handles PNG/TIFF/JPEG.
    // Wrap in ManuallyDrop so PROPVARIANT::drop does not call CoTaskMemFree on the stack GUID.
    let mut bmp_guid = WiaImgFmt_BMP;
    let fmt_spec = [PROPSPEC {
        ulKind: PRSPEC_PROPID,
        Anonymous: PROPSPEC_0 {
            propid: WIA_IPA_FORMAT,
        },
    }];
    let fmt_var = std::mem::ManuallyDrop::new(make_clsid_propvariant(&mut bmp_guid));
    // SAFETY: `bmp_guid` lives for the duration of WriteMultiple, and ManuallyDrop prevents freeing stack memory.
    let _ =
        unsafe { props.WriteMultiple(1, fmt_spec.as_ptr(), &*fmt_var as *const PROPVARIANT, 2) };

    Ok(())
}

type ProgressFn = Box<dyn FnMut(f32, &str) + Send>;

#[implement(IWiaTransferCallback)]
struct TransferCallback {
    stream: Arc<Mutex<Option<IStream>>>,
    on_progress: Mutex<ProgressFn>,
}

impl IWiaTransferCallback_Impl for TransferCallback_Impl {
    fn TransferCallback(
        &self,
        _lflags: i32,
        pwiatransferparams: *const WiaTransferParams,
    ) -> windows::core::Result<()> {
        if pwiatransferparams.is_null() {
            return Ok(());
        }
        // SAFETY: WIA passes a valid pointer to WiaTransferParams during Download.
        let params = unsafe { &*pwiatransferparams };
        if params.hrErrorStatus.is_err() {
            return Err(windows::core::Error::from(params.hrErrorStatus));
        }

        let pct = (params.lPercentComplete.clamp(0, 100) as f32) / 100.0;
        let scaled = 0.15 + pct * 0.80;

        if let Ok(mut cb) = self.on_progress.lock() {
            if params.lMessage == WIA_TRANSFER_MSG_END_OF_STREAM as i32 {
                cb(0.97, "Decoding scanned page...");
            } else if params.lMessage == WIA_TRANSFER_MSG_STATUS as i32 {
                cb(
                    scaled,
                    &format!("Scanning... {}%", params.lPercentComplete.clamp(0, 100)),
                );
            }
        }
        Ok(())
    }

    fn GetNextStream(
        &self,
        _lflags: i32,
        _bstritemname: &BSTR,
        _bstrfullitemname: &BSTR,
    ) -> windows::core::Result<IStream> {
        // SAFETY: Creates an in-memory COM IStream backed by HGLOBAL.
        let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }?;
        if let Ok(mut guard) = self.stream.lock() {
            *guard = Some(stream.clone());
        }
        Ok(stream)
    }
}

fn read_all_stream_bytes(stream: &IStream) -> Result<Vec<u8>, AppError> {
    // SAFETY: Seek back to start of stream before reading.
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }
        .map_err(|e| AppError::Wia(format!("Failed to rewind scan stream: {e}")))?;

    let mut out = Vec::new();
    let mut buf = [0u8; 64 * 1024];

    loop {
        let mut bytes_read: u32 = 0;
        // SAFETY: Read up to buf.len() bytes into buf.
        let hr = unsafe {
            stream.Read(
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                Some(&mut bytes_read),
            )
        };
        if hr.is_err() {
            return Err(AppError::Wia(format!(
                "Failed to read scanned data (HRESULT 0x{:08X})",
                hr.0 as u32
            )));
        }
        if bytes_read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..bytes_read as usize]);
    }

    Ok(out)
}

fn map_wia_error(hr: HRESULT, fallback: &str) -> AppError {
    match hr.0 {
        WIA_ERROR_BUSY => AppError::ScannerBusy,
        WIA_ERROR_OFFLINE => AppError::ScannerOffline,
        WIA_ERROR_PAPER_EMPTY => {
            AppError::Wia("No page detected in scanner feeder/glass.".to_owned())
        }
        WIA_ERROR_COVER_OPEN => {
            AppError::Wia("Scanner lid is open. Close the lid and try again.".to_owned())
        }
        WIA_ERROR_WARMING_UP => AppError::Wia(
            "Scanner is warming up. Please wait a few seconds and try again.".to_owned(),
        ),
        _ => AppError::Wia(fallback.to_owned()),
    }
}

fn make_i4_propvariant(val: i32) -> PROPVARIANT {
    let mut var = PROPVARIANT::default();
    // SAFETY: Initializes PROPVARIANT inner union as VT_I4.
    unsafe {
        (*var.Anonymous.Anonymous).vt = VT_I4;
        (*var.Anonymous.Anonymous).Anonymous.lVal = val;
    }
    var
}

fn make_clsid_propvariant(guid: &mut GUID) -> PROPVARIANT {
    let mut var = PROPVARIANT::default();
    // SAFETY: Initializes PROPVARIANT inner union as VT_CLSID pointing to `guid`.
    unsafe {
        (*var.Anonymous.Anonymous).vt = VT_CLSID;
        (*var.Anonymous.Anonymous).Anonymous.puuid = guid as *mut GUID;
    }
    var
}

fn read_scanner_info(
    prop_storage: &IWiaPropertyStorage,
) -> Result<Option<ScannerDevice>, AppError> {
    let specs = [
        PROPSPEC {
            ulKind: PRSPEC_PROPID,
            Anonymous: PROPSPEC_0 {
                propid: WIA_DIP_DEV_ID,
            },
        },
        PROPSPEC {
            ulKind: PRSPEC_PROPID,
            Anonymous: PROPSPEC_0 {
                propid: WIA_DIP_DEV_NAME,
            },
        },
        PROPSPEC {
            ulKind: PRSPEC_PROPID,
            Anonymous: PROPSPEC_0 {
                propid: WIA_DIP_DEV_DESC,
            },
        },
        PROPSPEC {
            ulKind: PRSPEC_PROPID,
            Anonymous: PROPSPEC_0 {
                propid: WIA_DIP_DEV_TYPE,
            },
        },
    ];

    let mut variants: [PROPVARIANT; 4] = Default::default();

    // SAFETY: ReadMultiple fills variants matching specs length (4).
    let read_res = unsafe {
        prop_storage.ReadMultiple(specs.len() as u32, specs.as_ptr(), variants.as_mut_ptr())
    };

    if let Err(e) = read_res {
        clear_variants(&mut variants);
        return Err(AppError::Wia(format!(
            "Failed to read scanner properties: {e}"
        )));
    }

    let id = propvariant_to_string(&variants[0]).unwrap_or_default();
    let name = propvariant_to_string(&variants[1]).unwrap_or_default();
    let description = propvariant_to_string(&variants[2]).unwrap_or_default();
    let dev_type = propvariant_to_i32(&variants[3]).unwrap_or(0);

    clear_variants(&mut variants);

    // WIA device type low word is StiDeviceTypeScanner (1).
    let is_scanner = (dev_type & 0xFFFF) == STI_DEVICE_TYPE_SCANNER;
    if !is_scanner || id.is_empty() {
        return Ok(None);
    }

    Ok(Some(ScannerDevice {
        id,
        name,
        description,
    }))
}

fn clear_variants(variants: &mut [PROPVARIANT]) {
    for v in variants {
        // SAFETY: Each PROPVARIANT was initialized by Default or ReadMultiple.
        unsafe {
            let _ = PropVariantClear(v);
        }
    }
}

fn propvariant_to_string(var: &PROPVARIANT) -> Option<String> {
    // SAFETY: Inspecting vt and union pointer for BSTR / LPWSTR only when vt matches.
    unsafe {
        let vt = var.Anonymous.Anonymous.vt;
        if vt == VT_BSTR {
            let bstr = &var.Anonymous.Anonymous.Anonymous.bstrVal;
            if bstr.is_empty() {
                None
            } else {
                Some(bstr.to_string())
            }
        } else if vt == VT_LPWSTR {
            let ptr = var.Anonymous.Anonymous.Anonymous.pwszVal;
            if ptr.is_null() {
                None
            } else {
                Some(ptr.to_string().unwrap_or_default())
            }
        } else {
            None
        }
    }
}

fn propvariant_to_i32(var: &PROPVARIANT) -> Option<i32> {
    // SAFETY: Inspecting vt and integer union field only when vt matches.
    unsafe {
        let vt = var.Anonymous.Anonymous.vt;
        if vt == VT_I4 {
            Some(var.Anonymous.Anonymous.Anonymous.lVal)
        } else if vt == VT_UI4 {
            Some(var.Anonymous.Anonymous.Anonymous.ulVal as i32)
        } else {
            None
        }
    }
}

fn propvariant_to_guid(var: &PROPVARIANT) -> Option<GUID> {
    // SAFETY: Inspecting vt and puuid only when vt == VT_CLSID and pointer is non-null.
    unsafe {
        if var.Anonymous.Anonymous.vt == VT_CLSID {
            let ptr = var.Anonymous.Anonymous.Anonymous.puuid;
            if ptr.is_null() {
                None
            } else {
                Some(*ptr)
            }
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_saved_or_canon_scanner() {
        let scanners = vec![
            ScannerDevice {
                id: "other-1".to_owned(),
                name: "Generic WIA Scanner".to_owned(),
                description: "Generic".to_owned(),
            },
            ScannerDevice {
                id: "canon-1".to_owned(),
                name: "Canon G2010 series".to_owned(),
                description: "Canon G2010".to_owned(),
            },
        ];

        assert_eq!(pick_default_scanner_index(&scanners, None), Some(1));
        assert_eq!(
            pick_default_scanner_index(&scanners, Some("other-1")),
            Some(0)
        );
        assert_eq!(pick_default_scanner_index(&[], None), None);
    }

    #[test]
    fn decode_wia_image_recovers_bmp_missing_trailing_padding() {
        use image::{ImageFormat, Rgb, RgbImage};
        use std::io::Cursor;

        let img = RgbImage::from_pixel(5, 3, Rgb([10, 20, 30]));
        let mut bmp_bytes = Vec::new();
        let res = img.write_to(&mut Cursor::new(&mut bmp_bytes), ImageFormat::Bmp);
        assert!(res.is_ok());

        // Drop the last 2 padding bytes as some Canon WIA BMP streams do.
        bmp_bytes.truncate(bmp_bytes.len().saturating_sub(2));
        let decoded = decode_wia_image(bmp_bytes);
        assert!(decoded.is_ok());
        if let Ok(d) = decoded {
            assert_eq!(d.width(), 5);
            assert_eq!(d.height(), 3);
        }
    }
}
