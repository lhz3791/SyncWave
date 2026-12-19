// 全局错误类型：所有子系统错误统一收口。
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),

    #[error("json: {0}")]
    Json(#[from] serde_json::Error),

    #[error("加密错误: {0}")]
    Crypto(String),

    #[error("协议错误: {0}")]
    Protocol(String),

    #[error("网络错误: {0}")]
    Net(String),

    #[error("剪贴板错误: {0}")]
    Clipboard(String),

    #[error("设备未配对: {0}")]
    NotPaired(String),

    #[error("设备不存在: {0}")]
    UnknownDevice(String),

    #[error("配置错误: {0}")]
    Config(String),

    #[error("mDNS 错误: {0}")]
    Mdns(String),

    #[error("图片处理错误: {0}")]
    Image(String),

    #[error("操作取消")]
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
        AppError::Net("操作超时".into())
    }
}

impl From<ed25519_dalek::SignatureError> for AppError {
    fn from(e: ed25519_dalek::SignatureError) -> Self {
        AppError::Crypto(format!("签名: {e}"))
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
