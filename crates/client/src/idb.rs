//! Minimal IndexedDB (docs/design/web-client.md), wasm32 only: persists the picked
//! `FileSystemDirectoryHandle` across reloads. A handle is structured-cloneable but
//! not JSON — IndexedDB is the standard place to keep one (`localStorage`/
//! `sessionStorage` can't hold it) so the player doesn't have to click "Choose OpenHL
//! folder" every single visit, only when the browser hasn't seen this origin+folder
//! before or permission was revoked.
//!
//! One database, one object store, one key — this is not a general IndexedDB wrapper.

use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;
use web_sys::{FileSystemDirectoryHandle, IdbDatabase, IdbRequest, IdbTransactionMode};

const DB_NAME: &str = "openhl-fsa";
const STORE: &str = "handles";
const KEY: &str = "root";

/// Wraps any `IdbRequest`'s (or subtype's, e.g. `IdbOpenDbRequest`) one-shot
/// success/error events as a `Future` resolving to `request.result`.
fn request_future(req: &IdbRequest) -> impl std::future::Future<Output = Result<JsValue, JsValue>> {
    let ok_req = req.clone();
    let promise = js_sys::Promise::new(&mut |resolve, reject| {
        let ok_req = ok_req.clone();
        let onsuccess = Closure::once(move |_: web_sys::Event| {
            let _ = resolve.call1(&JsValue::NULL, &ok_req.result().unwrap_or(JsValue::NULL));
        });
        req.set_onsuccess(Some(onsuccess.as_ref().unchecked_ref()));
        onsuccess.forget();
        let onerror = Closure::once(move |_: web_sys::Event| {
            let _ = reject.call1(&JsValue::NULL, &JsValue::from_str("IndexedDB request failed"));
        });
        req.set_onerror(Some(onerror.as_ref().unchecked_ref()));
        onerror.forget();
    });
    JsFuture::from(promise)
}

async fn open_db() -> Result<IdbDatabase, JsValue> {
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("no window"))?;
    let factory = window.indexed_db()?.ok_or_else(|| JsValue::from_str("no indexedDB"))?;
    let open_req = factory.open_with_u32(DB_NAME, 1)?;
    // First open (or a version bump): create the object store before `onsuccess` fires.
    let store_req = open_req.clone();
    let onupgrade = Closure::once(move |_: web_sys::Event| {
        if let Ok(db) = store_req.result().and_then(|r| r.dyn_into::<IdbDatabase>().map_err(Into::into)) {
            let _ = db.create_object_store(STORE);
        }
    });
    open_req.set_onupgradeneeded(Some(onupgrade.as_ref().unchecked_ref()));
    onupgrade.forget();
    let result = request_future(&open_req).await?;
    result.dyn_into()
}

/// Saves `handle` under the one key this module uses. Errors are logged, not
/// propagated — losing the ability to *remember* the folder for next time is a UX
/// regression, not a reason to fail the current session (the caller already has the
/// handle it just picked).
pub async fn save_root_handle(handle: &FileSystemDirectoryHandle) {
    let attempt = async {
        let db = open_db().await?;
        let tx = db.transaction_with_str_and_mode(STORE, IdbTransactionMode::Readwrite)?;
        let store = tx.object_store(STORE)?;
        let req = store.put_with_key(handle, &JsValue::from_str(KEY))?;
        request_future(&req).await
    };
    if let Err(e) = attempt.await {
        web_sys::console::warn_2(&"openhl: couldn't save the folder handle for next time:".into(), &e);
    }
}

/// The previously-saved handle, if any (`Ok(None)` = nothing saved yet, or the save
/// failed earlier — either way, fall back to showing the picker button).
pub async fn load_root_handle() -> Result<Option<FileSystemDirectoryHandle>, JsValue> {
    let db = open_db().await?;
    let tx = db.transaction_with_str(STORE)?;
    let store = tx.object_store(STORE)?;
    let req = store.get(&JsValue::from_str(KEY))?;
    let val = request_future(&req).await?;
    if val.is_undefined() || val.is_null() {
        return Ok(None);
    }
    Ok(val.dyn_into().ok())
}
