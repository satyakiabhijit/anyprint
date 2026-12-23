use thiserror::Error;

/// Application-wide error type with user-friendly hardware and I/O messages.
#[derive(Debug, Error, Clone)]
#[allow(dead_code)]
pub enum AppError {
    #[error("No scanner detected. Check that your Canon printer is turned on and the USB cable is connected.")]
    NoScannerFound,

    #[error("No printer detected. Check that your Canon printer is turned on, connected via USB, and its driver is installed.")]
    NoPrinterFound,

    #[error("Scanner is busy with another job. Wait a moment and try again.")]
    ScannerBusy,

    #[error("Scanner is offline or USB cable is unplugged. Reconnect the printer and click Refresh Devices.")]
    ScannerOffline,

    #[error("Printer is offline or USB cable is unplugged.")]
    PrinterOffline,

    #[error("Printer is out of paper. Load paper and try again.")]
    OutOfPaper,

    #[error("Windows Image Acquisition (WIA) error: {0}")]
    Wia(String),

    #[error("Windows Printing error: {0}")]
    Print(String),

    #[error("Image processing error: {0}")]
    Processing(String),

    #[error("Settings error: {0}")]
    Settings(String),

    #[error("UI initialization error: {0}")]
    Ui(String),
}
