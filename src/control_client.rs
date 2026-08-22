use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use std::net::IpAddr;

use crate::config::Config;

#[derive(Debug, Clone)]
pub struct ControlConnection {
    base_url: String,
    token: String,
}

impl ControlConnection {
    pub fn from_config(config: &Config) -> Result<Self> {
        let token_path = config.logging.log_dir.join("token");
        let token = std::fs::read_to_string(&token_path).with_context(|| {
            format!(
                "reading daemon token at {}; is the daemon running?",
                token_path.display()
            )
        })?;
        let token = token.trim().to_string();
        if token.is_empty() {
            bail!("daemon token at {} is empty", token_path.display());
        }

        let host = format_control_host(&config.defaults.control.server_host);
        let base_url = format!(
            "http://{host}:{}",
            config.defaults.control.server_port
        );
        Ok(Self { base_url, token })
    }

    pub fn url(&self, path: &str) -> String {
        assert!(path.starts_with('/'), "control paths must start with '/'");
        format!("{}{}", self.base_url, path)
    }

    pub fn authorize(
        &self,
        request: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        request.bearer_auth(&self.token)
    }
}

fn format_control_host(host: &str) -> String {
    if host.parse::<IpAddr>().is_ok_and(|ip| ip.is_ipv6())
        || (host.contains(':') && !(host.starts_with('[') && host.ends_with(']')))
    {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

pub fn decode_json<T: DeserializeOwned>(response: reqwest::blocking::Response) -> Result<T> {
    let status = response.status();
    let body = response.bytes().context("reading daemon response")?;
    if !status.is_success() {
        if let Ok(error) = serde_json::from_slice::<crate::server::ErrorResponse>(&body) {
            bail!("{}: {}", error.error, error.reason);
        }
        bail!(
            "daemon request failed ({status}): {}",
            String::from_utf8_lossy(&body).trim()
        );
    }
    serde_json::from_slice(&body).context("decoding daemon response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::server::ErrorResponse;
    use axum::{Json, Router, http::StatusCode, routing::get};
    use std::fs;
    use std::sync::mpsc;
    use std::thread;
    use tempfile::tempdir;

    #[test]
    fn control_connection_trims_token_and_formats_ipv4_and_ipv6_urls() {
        let temp = tempdir().expect("temporary directory");
        fs::write(temp.path().join("token"), "  daemon-token\n\t")
            .expect("write token");

        let mut config = Config::default();
        config.logging.log_dir = temp.path().to_path_buf();
        config.defaults.control.server_port = 4321;
        config.defaults.control.server_host = "127.0.0.1".to_string();

        let connection = ControlConnection::from_config(&config).expect("control connection");
        assert_eq!(connection.url("/healthz"), "http://127.0.0.1:4321/healthz");
        let request = connection
            .authorize(reqwest::blocking::Client::new().get(connection.url("/healthz")))
            .build()
            .expect("authorized request");
        assert_eq!(
            request.headers().get(reqwest::header::AUTHORIZATION),
            Some(&reqwest::header::HeaderValue::from_static(
                "Bearer daemon-token"
            ))
        );

        config.defaults.control.server_host = "::1".to_string();
        let connection = ControlConnection::from_config(&config).expect("IPv6 connection");
        assert_eq!(connection.url("/healthz"), "http://[::1]:4321/healthz");
    }

    #[test]
    fn decode_json_formats_daemon_error_response() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");
        let address = listener.local_addr().expect("listener address");
        let (shutdown_tx, shutdown_rx) = mpsc::channel();
        let server_thread = thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().expect("runtime");
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).expect("tokio listener");
                let app = Router::new().route(
                    "/",
                    get(|| async {
                        (
                            StatusCode::NOT_FOUND,
                            Json(ErrorResponse {
                                error: "not_found".to_string(),
                                reason: "missing".to_string(),
                            }),
                        )
                    }),
                );
                let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
                shutdown_tx.send(stop_tx).expect("send shutdown handle");
                axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        let _ = stop_rx.await;
                    })
                    .await
                    .expect("serve response");
            });
        });
        let stop_tx = shutdown_rx.recv().expect("receive shutdown handle");

        let response = reqwest::blocking::Client::new()
            .get(format!("http://{address}/"))
            .send()
            .expect("request error response");
        let error = decode_json::<serde_json::Value>(response).expect_err("decode should fail");
        assert!(error.to_string().contains("not_found: missing"));

        stop_tx.send(()).expect("stop server");
        server_thread.join().expect("join server");
    }
}
