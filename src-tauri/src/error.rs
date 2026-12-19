// 全局错误类型：所有子系统错误统一收口。
use crate::i18n::tr;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),

    #[error("json: {0}")]
    Json(#[from] serde_json::Error),

    #[error("{kind}: {0}", kind = tr("加密错误", "Encryption error"))]
    Crypto(String),

    #[error("{kind}: {0}", kind = tr("协议错误", "Protocol error"))]
    Protocol(String),

    #[error("{kind}: {0}", kind = tr("网络错误", "Network error"))]
    Net(String),

    #[error("{kind}: {0}", kind = tr("剪贴板错误", "Clipboard error"))]
    Clipboard(String),

    #[error("{kind}: {0}", kind = tr("设备未配对", "Device not paired"))]
    NotPaired(String),

    #[error("{kind}: {0}", kind = tr("设备不存在", "Device not found"))]
    UnknownDevice(String),

    #[error("{kind}: {0}", kind = tr("配置错误", "Settings error"))]
    Config(String),

    #[error("{kind}: {0}", kind = tr("mDNS 错误", "mDNS error"))]
    Mdns(String),

    #[error("{kind}: {0}", kind = tr("图片处理错误", "Image error"))]
    Image(String),

    #[error("{}", tr("操作取消", "Cancelled"))]
    Cancelled,

    #[error("{0}")]
    Other(String),
}

impl From<spake2::Error> for AppError {
    fn from(e: spake2::Error) -> Self {
        AppError::Crypto(format!("SPAKE2: {e}"))
    }
}

impl From<tokio::time::error::Elapsed> for AppError {
    fn from(_: tokio::time::error::Elapsed) -> Self {
        AppError::Net(tr("操作超时", "Operation timed out").into())
    }
}

impl From<ed25519_dalek::SignatureError> for AppError {
    fn from(e: ed25519_dalek::SignatureError) -> Self {
        AppError::Crypto(tr_format!("签名: {e}", "Signature: {e}"))
    }
}

impl From<image::ImageError> for AppError {
    fn from(e: image::ImageError) -> Self {
        AppError::Image(format!("{e}"))
    }
}

impl AppError {
    pub fn net(msg: impl Into<String>) -> Self {
        AppError::Net(msg.into())
    }
    pub fn protocol(msg: impl Into<String>) -> Self {
        AppError::Protocol(msg.into())
    }
    pub fn crypto(msg: impl Into<String>) -> Self {
        AppError::Crypto(msg.into())
    }
    pub fn clipboard(msg: impl Into<String>) -> Self {
        AppError::Clipboard(msg.into())
    }
}

pub type AppResult<T> = Result<T, AppError>;
