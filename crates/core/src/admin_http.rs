use reqwest::{RequestBuilder, StatusCode, header::CONTENT_TYPE};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{Error, Result, http_client};

pub(crate) fn form(request: RequestBuilder, pairs: &[(String, String)]) -> RequestBuilder {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    request
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(body)
}

pub(crate) async fn response(
    request: RequestBuilder,
    service: &str,
    write: bool,
) -> Result<reqwest::Response> {
    let response = request.send().await.map_err(|_| {
        if write {
            Error::SearchWriteUnknown
        } else {
            Error::ConnectionLost
        }
    })?;
    check_status(response, service, write)
}

pub(crate) fn check_status(
    response: reqwest::Response,
    service: &str,
    write: bool,
) -> Result<reqwest::Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if write && status.is_server_error() {
        return Err(Error::SearchWriteUnknown);
    }
    Err(Error::Invalid(match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            format!("{service} 认证失败或账号缺少权限")
        }
        _ => format!("{service} 返回 HTTP {}", status.as_u16()),
    }))
}

pub(crate) async fn json<T: DeserializeOwned>(
    response: reqwest::Response,
    write: bool,
) -> Result<T> {
    let malformed = || {
        if write {
            Error::SearchWriteUnknown
        } else {
            Error::Invalid("服务返回了无法识别的管理响应".into())
        }
    };
    let bytes = http_client::bounded_body(response, 8 * 1024 * 1024)
        .await
        .map_err(|_| malformed())?;
    serde_json::from_slice(&bytes).map_err(|_| malformed())
}

pub(crate) fn value<T: DeserializeOwned>(value: Value, service: &str) -> Result<T> {
    serde_json::from_value(value)
        .map_err(|_| Error::Invalid(format!("{service} 返回了无法识别的管理响应")))
}

pub(crate) fn pair(key: &str, value: impl ToString) -> (String, String) {
    (key.into(), value.to_string())
}
