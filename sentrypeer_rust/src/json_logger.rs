/* SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only  */
/* Copyright (c) 2021 - 2026 Gavin Henry <ghenry@sentrypeer.org> */
/*
   _____            _              _____
  / ____|          | |            |  __ \
 | (___   ___ _ __ | |_ _ __ _   _| |__) |__  ___ _ __
  \___ \ / _ \ '_ \| __| '__| | | |  ___/ _ \/ _ \ '__|
  ____) |  __/ | | | |_| |  | |_| | |  |  __/  __/ |
 |_____/ \___|_| |_|\__|_|   \__, |_|   \___|\___|_|
                              __/ |
                             |___/
*/
use crate::cli;
use libc::c_char;
use std::borrow::Cow;
use std::ffi::{CStr, CString};
use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::time::Duration;
// Our C FFI functions
use crate::{
    OAUTH2_ACCESS_TOKEN_MAX_LEN, PACKAGE_NAME, PACKAGE_VERSION, SENTRYPEER_OAUTH2_AUDIENCE,
    SENTRYPEER_OAUTH2_GRANT_TYPE, SENTRYPEER_OAUTH2_TOKEN_URL, bad_actor, bad_actor_new,
    oauth2_access_token_copy, oauth2_access_token_invalidate, oauth2_access_token_store,
    sentrypeer_config,
};

fn c_char_ptr_to_str<'a>(ptr: *const c_char) -> &'a str {
    if ptr.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(ptr) }.to_str().unwrap_or("")
    }
}

/// Text for a JSON field. Invalid UTF-8 becomes U+FFFD, so the rest of the
/// text stays readable.
fn c_char_ptr_to_json_text<'a>(ptr: *const c_char) -> Cow<'a, str> {
    if ptr.is_null() {
        Cow::Borrowed("")
    } else {
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy()
    }
}

fn json_val_to_cstring(val: &serde_json::Value, key: &str) -> CString {
    let s = val.get(key).and_then(|v| v.as_str()).unwrap_or("not_found");
    CString::new(s).unwrap_or_else(|_| CString::new("not_found").unwrap_or_default())
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bad_actor_to_json_rs(
    sentrypeer_c_config: *const sentrypeer_config,
    bad_actor_event: *const bad_actor,
) -> *mut c_char {
    let debug_mode = if sentrypeer_c_config.is_null() {
        false
    } else {
        (unsafe { *sentrypeer_c_config }).debug_mode
    };
    let verbose_mode = if sentrypeer_c_config.is_null() {
        false
    } else {
        (unsafe { *sentrypeer_c_config }).verbose_mode
    };

    if bad_actor_event.is_null() {
        return std::ptr::null_mut();
    }

    // Make our JSON by hand with serde_json::json!()
    let json = serde_json::json!({
        "app_name": cli::cstr_to_string(PACKAGE_NAME),
        "app_version": cli::cstr_to_string(PACKAGE_VERSION),
        "event_timestamp": c_char_ptr_to_json_text(unsafe { (*bad_actor_event).event_timestamp }),
        "event_uuid": c_char_ptr_to_json_text(unsafe { (*bad_actor_event).event_uuid }),
        "created_by_node_id": c_char_ptr_to_json_text(unsafe { (*bad_actor_event).created_by_node_id }),
        "collected_method": c_char_ptr_to_json_text(unsafe { (*bad_actor_event).collected_method }),
        "transport_type": c_char_ptr_to_json_text(unsafe { (*bad_actor_event).transport_type }),
        "source_ip": c_char_ptr_to_json_text(unsafe { (*bad_actor_event).source_ip }),
        "destination_ip": c_char_ptr_to_json_text(unsafe { (*bad_actor_event).destination_ip }),
        "called_number": c_char_ptr_to_json_text(unsafe { (*bad_actor_event).called_number }),
        "sip_method": c_char_ptr_to_json_text(unsafe { (*bad_actor_event).method }),
        "sip_user_agent": c_char_ptr_to_json_text(unsafe { (*bad_actor_event).user_agent }),
        "sip_message": c_char_ptr_to_json_text(unsafe { (*bad_actor_event).sip_message }),
    });

    if debug_mode || verbose_mode {
        eprintln!("Bad actor in JSON format: {:?}", json.to_string());
    }

    // Return the JSON as a C string which must be freed
    let json_string = json.to_string();
    match CString::new(json_string) {
        Ok(c_str) => c_str.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn free_json_rs(json: *mut c_char) {
    if json.is_null() {
        return;
    }

    let _ = unsafe { CString::from_raw(json) };
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn json_to_bad_actor_rs(
    sentrypeer_c_config: *const sentrypeer_config,
    json_to_convert: *const c_char,
) -> *mut bad_actor {
    let debug_mode = if sentrypeer_c_config.is_null() {
        false
    } else {
        (unsafe { *sentrypeer_c_config }).debug_mode
    };
    let verbose_mode = if sentrypeer_c_config.is_null() {
        false
    } else {
        (unsafe { *sentrypeer_c_config }).verbose_mode
    };

    if json_to_convert.is_null() {
        return std::ptr::null_mut();
    }

    let json_str = match unsafe { CStr::from_ptr(json_to_convert) }.to_str() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Invalid UTF-8 in JSON string: {e}");
            return std::ptr::null_mut();
        }
    };

    if debug_mode || verbose_mode {
        eprintln!("JSON to convert to a bad_actor: {json_str:?}");
    }

    let v: serde_json::Value = match serde_json::from_str(json_str) {
        Ok(val) => val,
        Err(e) => {
            eprintln!("Failed to parse JSON string: {e}");
            return std::ptr::null_mut();
        }
    };

    unsafe {
        bad_actor_new(
            json_val_to_cstring(&v, "sip_message").into_raw(),
            json_val_to_cstring(&v, "source_ip").into_raw(),
            json_val_to_cstring(&v, "destination_ip").into_raw(),
            json_val_to_cstring(&v, "called_number").into_raw(),
            json_val_to_cstring(&v, "sip_method").into_raw(),
            json_val_to_cstring(&v, "transport_type").into_raw(),
            json_val_to_cstring(&v, "sip_user_agent").into_raw(),
            json_val_to_cstring(&v, "collected_method").into_raw(),
            json_val_to_cstring(&v, "created_by_node_id").into_raw(),
        )
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn json_log_bad_actor_rs(
    sentrypeer_c_config: *const sentrypeer_config,
    bad_actor_event: *const bad_actor,
) -> i32 {
    if sentrypeer_c_config.is_null() || bad_actor_event.is_null() {
        return libc::EXIT_FAILURE;
    }

    let log_file_ptr = (unsafe { *sentrypeer_c_config }).json_log_file;
    if log_file_ptr.is_null() {
        return libc::EXIT_FAILURE;
    }

    let log_file_name = match unsafe { CStr::from_ptr(log_file_ptr) }.to_str() {
        Ok(name) => name,
        Err(e) => {
            eprintln!("Invalid UTF-8 in JSON log file name: {e}");
            return libc::EXIT_FAILURE;
        }
    };

    let json = unsafe { bad_actor_to_json_rs(sentrypeer_c_config, bad_actor_event) };
    if json.is_null() {
        return libc::EXIT_FAILURE;
    }
    let json_str = match unsafe { CStr::from_ptr(json) }.to_str() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Invalid UTF-8 in generated JSON: {e}");
            unsafe { free_json_rs(json) };
            return libc::EXIT_FAILURE;
        }
    };

    let json_log_file = match OpenOptions::new()
        .append(true)
        .create(true)
        .open(log_file_name)
    {
        Ok(f) => f,
        Err(e) => {
            eprintln!("Could not open JSON log file: {e}");
            unsafe { free_json_rs(json) };
            return libc::EXIT_FAILURE;
        }
    };

    let mut buf = BufWriter::new(json_log_file);
    let json_str = format!("{json_str}\n");

    let write_result = match buf.write_all(json_str.as_bytes()) {
        Ok(()) => libc::EXIT_SUCCESS,
        Err(e) => {
            eprintln!("Error writing to JSON log file: {e}");
            libc::EXIT_FAILURE
        }
    };

    unsafe { free_json_rs(json) };
    write_result
}

/// The C WebHook POST gives up after the same time. Two attempts, each with
/// a token fetch, stay within the 10 s shutdown deadline.
const HTTP_TIMEOUT: Duration = Duration::from_secs(2);

/// A client that can't wait forever, as each save holds one of a few slots.
fn http_client() -> Option<reqwest::blocking::Client> {
    match reqwest::blocking::Client::builder()
        .connect_timeout(HTTP_TIMEOUT)
        .timeout(HTTP_TIMEOUT)
        .build()
    {
        Ok(client) => Some(client),
        Err(e) => {
            eprintln!("Failed to create HTTP client: {e}");
            None
        }
    }
}

/// Returns a copy of the cached OAuth2 token, if there is one.
fn cached_oauth2_token(sentrypeer_c_config: *mut sentrypeer_config) -> Option<String> {
    let token = unsafe { oauth2_access_token_copy(sentrypeer_c_config) };
    if token.is_null() {
        return None;
    }
    let copy = unsafe { CStr::from_ptr(token) }
        .to_string_lossy()
        .into_owned();
    // The C copy was made with malloc()
    unsafe { libc::free(token.cast()) };
    Some(copy)
}

fn fetch_oauth2_token(
    sentrypeer_c_config: *mut sentrypeer_config,
    debug_mode: bool,
) -> Option<String> {
    if debug_mode {
        eprintln!("Requesting OAuth2 Bearer Token");
    }

    let client_id = c_char_ptr_to_str((unsafe { *sentrypeer_c_config }).oauth2_client_id);
    let client_secret = c_char_ptr_to_str((unsafe { *sentrypeer_c_config }).oauth2_client_secret);

    let json_client_creds = serde_json::json!({
        "client_id": client_id,
        "client_secret": client_secret,
        "audience": cli::cstr_to_string(SENTRYPEER_OAUTH2_AUDIENCE),
        "grant_type": cli::cstr_to_string(SENTRYPEER_OAUTH2_GRANT_TYPE)
    });

    if debug_mode {
        eprintln!("Client credentials in JSON format: {json_client_creds}");
    }

    let url = cli::cstr_to_string(SENTRYPEER_OAUTH2_TOKEN_URL);
    let res = match http_client()?
        .post(&url)
        .header("Content-Type", "application/json")
        .body(json_client_creds.to_string())
        .send()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("OAuth2 Token Request POSTing failed: {e}");
            return None;
        }
    };

    if res.status() != 200 {
        eprintln!(
            "OAuth2 Token Request POSTing failed: HTTP response code: {:?}",
            res.status()
        );
        return None;
    }

    let access_token_json = match res.json::<serde_json::Value>() {
        Ok(val) => val,
        Err(e) => {
            eprintln!("Failed to parse JSON response: {e}");
            return None;
        }
    };

    let Some(access_token) = access_token_json
        .get("access_token")
        .and_then(|v| v.as_str())
    else {
        eprintln!("Failed to get access_token from JSON response");
        return None;
    };

    if debug_mode {
        eprintln!("Got access_token: {access_token:?}");
    }

    if !oauth2_token_within_limit(access_token) {
        eprintln!("access_token is longer than {OAUTH2_ACCESS_TOKEN_MAX_LEN} bytes");
        return None;
    }

    let Ok(access_token_c_str) = CString::new(access_token) else {
        eprintln!("access_token is not a valid C string");
        return None;
    };

    // C keeps its own copy
    unsafe { oauth2_access_token_store(sentrypeer_c_config, access_token_c_str.as_ptr()) };
    Some(access_token.to_string())
}

/// Tokens longer than the C side accepts are refused before they're cached.
fn oauth2_token_within_limit(access_token: &str) -> bool {
    usize::try_from(OAUTH2_ACCESS_TOKEN_MAX_LEN).is_ok_and(|max| access_token.len() <= max)
}

/// How the WebHook answered one POST.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Posted {
    Accepted,
    /// 401 or 403: the token was refused.
    Rejected,
    Failed,
}

fn post_webhook(url: &str, access_token: &str, body: &str, debug_mode: bool) -> Posted {
    let Some(client) = http_client() else {
        return Posted::Failed;
    };
    let res = match client
        .post(url)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("WebHook POSTing failed: {e}");
            return Posted::Failed;
        }
    };

    let status = res.status();
    if status == 200 || status == 201 {
        if debug_mode {
            eprintln!("WebHook POSTing succeeded: HTTP response code {status:?}");
        }
        Posted::Accepted
    } else if status == 401 || status == 403 {
        eprintln!("WebHook refused the OAuth2 token: HTTP response code: {status:?}");
        Posted::Rejected
    } else {
        eprintln!("WebHook POSTing failed: HTTP response code: {status:?}");
        Posted::Failed
    }
}

/// POSTs with the cached token, or a fetched one. A rejected token has
/// probably expired (they last a day): it is cleared, and the POST is tried
/// once more with a new one.
fn post_with_token_retry(
    mut cached: impl FnMut() -> Option<String>,
    mut fetch: impl FnMut() -> Option<String>,
    mut post: impl FnMut(&str) -> Posted,
    mut invalidate: impl FnMut(&str),
) -> i32 {
    for _attempt in 0..2 {
        let Some(access_token) = cached().or_else(&mut fetch) else {
            return libc::EXIT_FAILURE;
        };
        if !oauth2_token_within_limit(&access_token) {
            eprintln!("access_token is longer than {OAUTH2_ACCESS_TOKEN_MAX_LEN} bytes");
            // Clear it, so the next event fetches a new one instead of failing too
            invalidate(&access_token);
            return libc::EXIT_FAILURE;
        }
        match post(&access_token) {
            Posted::Accepted => return libc::EXIT_SUCCESS,
            Posted::Failed => return libc::EXIT_FAILURE,
            // Don't send the next event with a token that was refused
            Posted::Rejected => invalidate(&access_token),
        }
    }
    libc::EXIT_FAILURE
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn json_http_post_bad_actor_rs(
    sentrypeer_c_config: *mut sentrypeer_config,
    bad_actor_event: *const bad_actor,
) -> i32 {
    if sentrypeer_c_config.is_null() || bad_actor_event.is_null() {
        return libc::EXIT_FAILURE;
    }

    let debug_mode = (unsafe { *sentrypeer_c_config }).debug_mode
        || (unsafe { *sentrypeer_c_config }).verbose_mode;

    let json = unsafe { bad_actor_to_json_rs(sentrypeer_c_config, bad_actor_event) };
    if json.is_null() {
        return libc::EXIT_FAILURE;
    }
    let json_string = match unsafe { CStr::from_ptr(json) }.to_str() {
        Ok(s) => s.to_string(),
        Err(e) => {
            eprintln!("Invalid UTF-8 in generated JSON: {e}");
            unsafe { free_json_rs(json) };
            return libc::EXIT_FAILURE;
        }
    };
    unsafe { free_json_rs(json) };

    if !(unsafe { *sentrypeer_c_config }).oauth2_mode {
        return libc::EXIT_SUCCESS;
    }

    let url = c_char_ptr_to_str((unsafe { *sentrypeer_c_config }).webhook_url);

    post_with_token_retry(
        || cached_oauth2_token(sentrypeer_c_config),
        || fetch_oauth2_token(sentrypeer_c_config, debug_mode),
        |access_token| post_webhook(url, access_token, &json_string, debug_mode),
        |rejected| {
            if let Ok(rejected) = CString::new(rejected) {
                unsafe { oauth2_access_token_invalidate(sentrypeer_c_config, rejected.as_ptr()) };
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        PACKAGE_VERSION, bad_actor_destroy, bad_actor_new, http_daemon_init, http_daemon_stop,
        sentrypeer_config_destroy, sentrypeer_config_new, util_duplicate_string,
    };
    use pretty_assertions::assert_str_eq;
    use reqwest::blocking::Client;
    use serde_json::Value;

    #[test]
    fn test_bad_actor_to_json_rs() -> Result<(), Box<dyn std::error::Error>> {
        unsafe {
            let sentrypeer_c_config = sentrypeer_config_new();
            let bad_actor_event = bad_actor_new(
                util_duplicate_string(CString::new("SIP Message")?.as_ptr()),
                util_duplicate_string(CString::new("127.0.0.1")?.as_ptr()),
                util_duplicate_string(CString::new("127.0.0.1")?.as_ptr()),
                util_duplicate_string(CString::new("441234512346")?.as_ptr()),
                util_duplicate_string(CString::new("INVITE")?.as_ptr()),
                util_duplicate_string(CString::new("TLS")?.as_ptr()),
                util_duplicate_string(CString::new("SIPp")?.as_ptr()),
                util_duplicate_string(CString::new("responsive")?.as_ptr()),
                util_duplicate_string(
                    CString::new("460f30e4-ce1d-4d53-9004-dd40a1c4abc9")?.as_ptr(),
                ),
            );

            let bad_actor_json = bad_actor_to_json_rs(sentrypeer_c_config, bad_actor_event);
            let bad_actor_json_str = CStr::from_ptr(bad_actor_json).to_str()?;

            // Check our JSON string has a few expected fields
            let final_json: Value = serde_json::from_str(bad_actor_json_str)?;
            dbg!(&final_json["app_name"]);
            assert_eq!(final_json["app_name"], "sentrypeer");
            assert_eq!(final_json["sip_message"], "SIP Message");

            bad_actor_destroy(Box::into_raw(Box::new(bad_actor_event)));
            free_json_rs(bad_actor_json);
        }
        Ok(())
    }

    #[test]
    fn test_bad_actor_to_json_rs_keeps_text_around_invalid_utf8()
    -> Result<(), Box<dyn std::error::Error>> {
        unsafe {
            let sentrypeer_c_config = sentrypeer_config_new();
            let bad_actor_event = bad_actor_new(
                util_duplicate_string(CString::new(b"OPTIONS \xff sip:x".to_vec())?.as_ptr()),
                util_duplicate_string(CString::new("127.0.0.1")?.as_ptr()),
                util_duplicate_string(CString::new("127.0.0.1")?.as_ptr()),
                util_duplicate_string(CString::new("441234512346")?.as_ptr()),
                util_duplicate_string(CString::new("OPTIONS")?.as_ptr()),
                util_duplicate_string(CString::new("UDP")?.as_ptr()),
                util_duplicate_string(CString::new(b"agent\xfe".to_vec())?.as_ptr()),
                util_duplicate_string(CString::new("responsive")?.as_ptr()),
                util_duplicate_string(
                    CString::new("460f30e4-ce1d-4d53-9004-dd40a1c4abc9")?.as_ptr(),
                ),
            );

            let bad_actor_json = bad_actor_to_json_rs(sentrypeer_c_config, bad_actor_event);
            let final_json: Value = serde_json::from_str(CStr::from_ptr(bad_actor_json).to_str()?)?;
            assert_eq!(final_json["sip_message"], "OPTIONS \u{fffd} sip:x");
            assert_eq!(final_json["sip_user_agent"], "agent\u{fffd}");

            bad_actor_destroy(Box::into_raw(Box::new(bad_actor_event)));
            free_json_rs(bad_actor_json);
        }
        Ok(())
    }

    #[test]
    fn test_json_to_bad_actor_rs() -> Result<(), Box<dyn std::error::Error>> {
        unsafe {
            let sentrypeer_c_config = sentrypeer_config_new();
            let json_str = r#"{
                "app_name": "sentrypeer",
                "app_version": "0.1.0",
                "event_timestamp": "blah",
                "event_uuid": "460f30e4-ce1d-4d53-9004-dd40a1c4abc9",
                "created_by_node_id": "350f30e4-ce1d-4d53-9004-dd40a1c4abc8",
                "collected_method": "responsive",
                "transport_type": "UDP",
                "source_ip": "127.0.0.1",
                "destination_ip": "127.0.0.1",
                "called_number": "1234",
                "sip_method": "INVITE",
                "sip_user_agent": "SIPp",
                "sip_message": "INVITE"
            }"#;

            let bad_actor_event =
                json_to_bad_actor_rs(sentrypeer_c_config, CString::new(json_str)?.into_raw());
            assert_str_eq!(
                CStr::from_ptr((*bad_actor_event).collected_method).to_str()?,
                String::from("responsive")
            );

            // Clean up
            bad_actor_destroy(Box::into_raw(Box::new(bad_actor_event)));
        }
        Ok(())
    }

    #[test]
    fn test_json_log_bad_actor_rs() -> Result<(), Box<dyn std::error::Error>> {
        unsafe {
            let sentrypeer_c_config = sentrypeer_config_new();
            let bad_actor_event = bad_actor_new(
                util_duplicate_string(CString::new("SIP Message")?.as_ptr()),
                util_duplicate_string(CString::new("127.0.0.1")?.as_ptr()),
                util_duplicate_string(CString::new("127.0.0.1")?.as_ptr()),
                util_duplicate_string(CString::new("441234512346")?.as_ptr()),
                util_duplicate_string(CString::new("INVITE")?.as_ptr()),
                util_duplicate_string(CString::new("TLS")?.as_ptr()),
                util_duplicate_string(CString::new("SIPp")?.as_ptr()),
                util_duplicate_string(CString::new("responsive")?.as_ptr()),
                util_duplicate_string(
                    CString::new("460f30e4-ce1d-4d53-9004-dd40a1c4abc9")?.as_ptr(),
                ),
            );

            let result = json_log_bad_actor_rs(sentrypeer_c_config, bad_actor_event);
            assert_eq!(result, libc::EXIT_SUCCESS);

            // Clean up
            bad_actor_destroy(Box::into_raw(Box::new(bad_actor_event)));
        }
        Ok(())
    }

    #[test]
    fn test_http_api_health_check_version() -> Result<(), Box<dyn std::error::Error>> {
        unsafe {
            let sentrypeer_c_config = sentrypeer_config_new();
            assert_eq!(http_daemon_init(sentrypeer_c_config), libc::EXIT_SUCCESS);

            let health_check_endpoint = "http://localhost:8082/health-check";
            let client = Client::new();
            let res = client
                .get(health_check_endpoint)
                .header("Content-Type", "application/json")
                .send()?;

            assert_eq!(res.status(), 200);
            let body = res.text()?;
            dbg!(&body);
            assert!(body.contains(&cli::cstr_to_string(PACKAGE_VERSION)));

            assert_eq!(http_daemon_stop(sentrypeer_c_config), libc::EXIT_SUCCESS);
        }
        Ok(())
    }

    #[test]
    fn test_json_http_post_bad_actor_rs() -> Result<(), Box<dyn std::error::Error>> {
        unsafe {
            let sentrypeer_c_config = sentrypeer_config_new();
            (*sentrypeer_c_config).oauth2_mode = true;
            (*sentrypeer_c_config).debug_mode = true;

            let bad_actor_event = bad_actor_new(
                util_duplicate_string(CString::new("SIP Message")?.as_ptr()),
                util_duplicate_string(CString::new("127.0.0.1")?.as_ptr()),
                util_duplicate_string(CString::new("127.0.0.1")?.as_ptr()),
                util_duplicate_string(CString::new("441234512346")?.as_ptr()),
                util_duplicate_string(CString::new("INVITE")?.as_ptr()),
                util_duplicate_string(CString::new("TLS")?.as_ptr()),
                util_duplicate_string(CString::new("SIPp")?.as_ptr()),
                util_duplicate_string(CString::new("responsive")?.as_ptr()),
                util_duplicate_string(
                    CString::new("460f30e4-ce1d-4d53-9004-dd40a1c4abc9")?.as_ptr(),
                ),
            );

            let result = json_http_post_bad_actor_rs(sentrypeer_c_config, bad_actor_event);
            assert_eq!(result, libc::EXIT_FAILURE);

            // Clean up
            bad_actor_destroy(Box::into_raw(Box::new(bad_actor_event)));
        }
        Ok(())
    }

    /// Runs post_with_token_retry() against a fake WebHook that gives these
    /// answers. Returns its result, the tokens POSTed and the tokens cleared.
    fn retry_with(answers: &[Posted]) -> (i32, Vec<String>, Vec<String>) {
        let cache = std::cell::RefCell::new(Some("old".to_string()));
        let sent = std::cell::RefCell::new(Vec::new());
        let cleared = std::cell::RefCell::new(Vec::new());
        let result = post_with_token_retry(
            || cache.borrow().clone(),
            || {
                *cache.borrow_mut() = Some("new".to_string());
                Some("new".to_string())
            },
            |token| {
                let mut sent = sent.borrow_mut();
                sent.push(token.to_string());
                answers
                    .get(sent.len() - 1)
                    .copied()
                    .unwrap_or(Posted::Failed)
            },
            |token| {
                cleared.borrow_mut().push(token.to_string());
                let mut cache = cache.borrow_mut();
                if cache.as_deref() == Some(token) {
                    *cache = None;
                }
            },
        );
        (result, sent.into_inner(), cleared.into_inner())
    }

    #[test]
    fn test_post_retries_once_with_new_token() {
        let (result, sent, cleared) = retry_with(&[Posted::Rejected, Posted::Accepted]);
        assert_eq!(result, libc::EXIT_SUCCESS);
        assert_eq!(sent, ["old", "new"]);
        assert_eq!(cleared, ["old"]);
    }

    #[test]
    fn test_post_clears_token_rejected_twice() {
        let (result, sent, cleared) = retry_with(&[Posted::Rejected, Posted::Rejected]);
        assert_eq!(result, libc::EXIT_FAILURE);
        assert_eq!(sent, ["old", "new"]);
        assert_eq!(cleared, ["old", "new"]);
    }

    #[test]
    fn test_post_rejects_oversized_cached_token() -> Result<(), Box<dyn std::error::Error>> {
        let max = usize::try_from(OAUTH2_ACCESS_TOKEN_MAX_LEN)?;
        let oversized = "a".repeat(max + 1);
        let cache = std::cell::RefCell::new(Some(oversized.clone()));
        let mut posted = false;
        let mut fetched = false;
        let result = post_with_token_retry(
            || cache.borrow().clone(),
            || {
                fetched = true;
                None
            },
            |_| {
                posted = true;
                Posted::Accepted
            },
            |token| {
                let mut cache = cache.borrow_mut();
                if cache.as_deref() == Some(token) {
                    *cache = None;
                }
            },
        );
        assert_eq!(result, libc::EXIT_FAILURE);
        assert!(!posted);
        assert!(!fetched);
        // Cleared, so the next event fetches a new token
        assert_eq!(cache.into_inner(), None);
        Ok(())
    }

    #[test]
    fn test_post_failure_is_not_retried() {
        let (result, sent, cleared) = retry_with(&[Posted::Failed]);
        assert_eq!(result, libc::EXIT_FAILURE);
        assert_eq!(sent, ["old"]);
        assert!(cleared.is_empty());
    }

    #[test]
    fn test_webhook_post_times_out() -> Result<(), Box<dyn std::error::Error>> {
        // Accepts connections but never answers
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/", listener.local_addr()?);

        let started = std::time::Instant::now();
        assert_eq!(post_webhook(&url, "token", "{}", false), Posted::Failed);
        assert!(started.elapsed() < HTTP_TIMEOUT * 2);
        Ok(())
    }

    #[test]
    fn test_oauth2_token_invalidated_by_contents() -> Result<(), Box<dyn std::error::Error>> {
        unsafe {
            let mut sentrypeer_c_config = sentrypeer_config_new();
            oauth2_access_token_store(sentrypeer_c_config, c"cached".as_ptr());

            oauth2_access_token_invalidate(sentrypeer_c_config, c"other".as_ptr());
            assert_eq!(
                cached_oauth2_token(sentrypeer_c_config).as_deref(),
                Some("cached")
            );

            // A separate copy with the same contents clears it
            let copy = CString::new("cached")?;
            oauth2_access_token_invalidate(sentrypeer_c_config, copy.as_ptr());
            assert_eq!(cached_oauth2_token(sentrypeer_c_config), None);

            sentrypeer_config_destroy(&mut sentrypeer_c_config);
        }
        Ok(())
    }

    #[test]
    fn test_oauth2_token_max_len() -> Result<(), Box<dyn std::error::Error>> {
        let max = usize::try_from(OAUTH2_ACCESS_TOKEN_MAX_LEN)?;
        assert!(oauth2_token_within_limit(&"a".repeat(max)));
        assert!(!oauth2_token_within_limit(&"a".repeat(max + 1)));
        Ok(())
    }
}
