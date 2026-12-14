//! netdisk-api 独立部署入口：组装已抽到 `netdisk_api::build_router`，网关复用同一函数。

use std::net::SocketAddr;
use std::process::ExitCode;

use axum::serve;
use netdisk_api::{build_router, Config};
use tokio::net::TcpListener;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with(tracing_subscriber::fmt::layer())
        .init();

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("配置缺失，启动失败：{}", err.code());
            return ExitCode::FAILURE;
        }
    };
    let app = match build_router(&config).await {
        Ok(app) => app,
        Err(err) => {
            eprintln!("模块组装失败：{}", err.code());
            return ExitCode::FAILURE;
        }
    };
    let listener = match TcpListener::bind(&config.bind).await {
        Ok(listener) => listener,
        Err(_) => {
            eprintln!("监听地址不可用：{}", config.bind);
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(address = %config.bind, "drafftink-netdisk 已启动");
    if serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .is_err()
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
