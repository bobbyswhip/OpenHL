//! Browser entry point for `openhl view` (docs/design/web-client.md), wasm32 only.
//!
//! Two independent asset paths, chosen by whether the page has dev/test query
//! params:
//!
//! - **Dev/test** (`?root=...&mesh=...&mdir=...`, `?animset=biped&ramp=1` to drive
//!   the state machine): relative URLs served by a plain static HTTP server. Fully
//!   automatable — this is what the headless-Chrome proof in the design doc drives.
//! - **Production**: no query params → a "Choose OpenHL folder" button
//!   (`showDirectoryPicker`, needs a real click; the design doc explains why this
//!   can't be scripted) reads through [`crate::fsa::FsaAssetReader`] instead, with
//!   the picked handle persisted in IndexedDB ([`crate::idb`]) so returning players
//!   don't have to pick it again. The page's status text always says what's
//!   happening (see `set_status`), so a person watching it knows whether it's
//!   idle, loading, running, or failed, and why.
//!
//! Either way, the material index (`hlmaterial::WasmManifest`) is built up front —
//! fetched (`_manifest.json` + every `.json`'s text) for the HTTP path, listed live
//! from the handle for FSA — because the browser can't `std::fs::read_dir` /
//! `read_to_string` on demand the way the native build does.

use std::{collections::HashMap, path::{Path, PathBuf}};

use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Document, FileSystemDirectoryHandle, HtmlElement};

use crate::{fsa::FsaAssetReader, hlmaterial, idb, viewer};

/// The biped animation set (docs/design/web-client.md): a repo config file, not
/// game data, so it's compiled in rather than fetched/read from either backend —
/// one less moving part on both paths.
const BIPED_RON: &str = include_str!("../../../assets/animsets/biped.ron");

// ---------------------------------------------------------------------------
// Query string (dev/test path)
// ---------------------------------------------------------------------------

fn query() -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(window) = web_sys::window() else { return out };
    let Ok(search) = window.location().search() else { return out };
    for pair in search.trim_start_matches('?').split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            out.insert(k.to_string(), v.to_string());
        }
    }
    out
}

async fn fetch_text(url: &str) -> Option<String> {
    let window = web_sys::window()?;
    let resp_value = JsFuture::from(window.fetch_with_str(url)).await.ok()?;
    let resp: web_sys::Response = resp_value.dyn_into().ok()?;
    if !resp.ok() {
        return None;
    }
    JsFuture::from(resp.text().ok()?).await.ok()?.as_string()
}

// ---------------------------------------------------------------------------
// Page status (both paths)
// ---------------------------------------------------------------------------

fn document() -> Option<Document> {
    web_sys::window()?.document()
}

/// Updates (creating on first call) a `<p id="openhl-status">` fixed at the top of
/// the page — "make the page state obvious" per the design doc.
fn set_status(text: &str) {
    web_sys::console::log_1(&format!("openhl: {text}").into());
    let Some(doc) = document() else { return };
    let el = match doc.get_element_by_id("openhl-status") {
        Some(e) => e,
        None => {
            let Ok(e) = doc.create_element("p") else { return };
            e.set_id("openhl-status");
            if let Some(style) = e.dyn_ref::<HtmlElement>().map(HtmlElement::style) {
                let _ = style.set_css_text(
                    "position:fixed;top:8px;left:8px;margin:0;padding:6px 10px;z-index:1000;\
                     font:13px/1.4 monospace;color:#eee;background:#000a;border-radius:4px;\
                     max-width:70vw;white-space:pre-wrap;",
                );
            }
            if let Some(body) = doc.body() {
                let _ = body.append_child(&e);
            }
            e
        }
    };
    el.set_text_content(Some(text));
}

fn log_err(e: anyhow::Error) {
    set_status(&format!("failed: {e:#}"));
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn main() {
    console_error_panic_hook::set_once();
    let q = query();
    if q.contains_key("root") || q.contains_key("mesh") || q.contains_key("mdir") {
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(e) = run_http(q).await {
                log_err(e);
            }
        });
    } else {
        wasm_bindgen_futures::spawn_local(async {
            if let Err(e) = start_production().await {
                log_err(e);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Dev/test path: HTTP
// ---------------------------------------------------------------------------

async fn run_http(q: HashMap<String, String>) -> anyhow::Result<()> {
    let get = |k: &str, default: &str| q.get(k).cloned().unwrap_or_else(|| default.to_string());
    let f32_arg = |k: &str| q.get(k).and_then(|s| s.parse::<f32>().ok());

    let root = get("root", "assets/world");
    let mesh = get("mesh", "meshes/SM_Ivy_Kit_N.glb");
    let mdir = get("mdir", "assets/world/materials");

    set_status(&format!("fetching material manifest from {mdir}..."));
    let manifest_url = format!("{mdir}/_manifest.json");
    let manifest_text =
        fetch_text(&manifest_url).await.ok_or_else(|| anyhow::anyhow!("fetch {manifest_url} failed (run tools/web-manifest.py?)"))?;
    let names: Vec<String> = serde_json::from_str(&manifest_text)?;
    let mut json_text = HashMap::new();
    for name in &names {
        if !name.to_lowercase().ends_with(".json") {
            continue;
        }
        let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        if let Some(text) = fetch_text(&format!("{mdir}/{name}")).await {
            json_text.insert(stem, text);
        }
    }
    set_status(&format!("{} files, {} json sidecars fetched; starting the viewer...", names.len(), json_text.len()));

    let animset = q.get("animset").map(|name| viewer::WebAnimSet {
        name: name.clone(),
        ron_text: ron_text_for(name),
        ramp: q.contains_key("ramp"),
    });
    let args = viewer::ViewArgs {
        meshes: vec![PathBuf::from(mesh)],
        anims: vec![],
        scale: f32_arg("scale").unwrap_or(1.0),
        zup: q.contains_key("zup"),
        screenshot: q.get("screenshot").map(|s| PathBuf::from(s.as_str())),
        exit_after: f32_arg("exit_after").or(q.get("screenshot").map(|_| 3.0)),
        materials: vec![],
        yaw: f32_arg("yaw").unwrap_or(34.0),
        pitch: f32_arg("pitch").unwrap_or(-14.0),
        zoom: f32_arg("zoom").unwrap_or(1.0),
        focus_height: f32_arg("focus_height"),
        animset: None, // set inside run_web once the plugin is built
        speed_ramp: false,
        screenshot_every: None,
        shots_dir: None,
    };
    viewer::run_web(
        args,
        viewer::WebMeshSource::Http(root.clone()),
        viewer::WebMaterialsSource::Http { dir: mdir, manifest: hlmaterial::WasmManifest { names, json_text } },
        animset,
    )
}

fn ron_text_for(name: &str) -> String {
    match name {
        "biped" => BIPED_RON.to_owned(),
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Production path: File System Access
// ---------------------------------------------------------------------------

async fn start_production() -> anyhow::Result<()> {
    set_status("checking for a remembered OpenHL folder...");
    if let Ok(Some(handle)) = idb::load_root_handle().await
        && permission_granted(&handle).await
    {
        set_status("remembered folder found; loading...");
        return run_fsa(handle).await;
    }
    show_choose_button();
    Ok(())
}

/// `queryPermission` never needs a user gesture (unlike `requestPermission`); if
/// it's not already granted we just show the button again rather than trying to
/// silently re-request without one.
async fn permission_granted(handle: &FileSystemDirectoryHandle) -> bool {
    let promise: js_sys::Promise = handle.query_permission().unchecked_into();
    JsFuture::from(promise).await.ok().and_then(|v| v.as_string()).as_deref() == Some("granted")
}

fn show_choose_button() {
    set_status("pick your OpenHL folder to start (the one holding mesh_SK_Biped_M.glb, materials\\, anim_*.glb)");
    let Some(doc) = document() else { return };
    if doc.get_element_by_id("openhl-choose").is_some() {
        return;
    }
    let Ok(btn) = doc.create_element("button") else { return };
    btn.set_id("openhl-choose");
    btn.set_text_content(Some("Choose OpenHL folder"));
    if let Some(style) = btn.dyn_ref::<HtmlElement>().map(HtmlElement::style) {
        let _ = style.set_css_text(
            "position:fixed;top:40px;left:8px;z-index:1000;padding:10px 16px;font:14px sans-serif;\
             cursor:pointer;",
        );
    }
    let closure = wasm_bindgen::closure::Closure::<dyn FnMut()>::new(move || {
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(e) = on_choose_clicked().await {
                log_err(e);
            }
        });
    });
    let target: &web_sys::EventTarget = btn.unchecked_ref();
    let _ = target.add_event_listener_with_callback("click", closure.as_ref().unchecked_ref());
    closure.forget();
    if let Some(body) = doc.body() {
        let _ = body.append_child(&btn);
    }
}

fn hide_choose_button() {
    let Some(doc) = document() else { return };
    if let Some(el) = doc.get_element_by_id("openhl-choose") {
        el.remove();
    }
}

/// Runs from inside the button's click handler's call stack (via the `Closure`
/// registered in [`show_choose_button`]), so `showDirectoryPicker`'s user-gesture
/// requirement is satisfied.
async fn on_choose_clicked() -> anyhow::Result<()> {
    let window = web_sys::window().ok_or_else(|| anyhow::anyhow!("no window"))?;
    set_status("waiting for folder selection...");
    let promise = window.show_directory_picker().map_err(|e| anyhow::anyhow!("showDirectoryPicker: {e:?}"))?;
    let promise: js_sys::Promise = promise.unchecked_into();
    let handle: FileSystemDirectoryHandle =
        JsFuture::from(promise).await.map_err(|e| anyhow::anyhow!("folder pick cancelled or failed: {e:?}"))?.dyn_into().unwrap();
    hide_choose_button();
    idb::save_root_handle(&handle).await;
    run_fsa(handle).await
}

async fn run_fsa(root: FileSystemDirectoryHandle) -> anyhow::Result<()> {
    set_status("listing the picked folder...");
    let root_names =
        FsaAssetReader::list_names(&root).await.map_err(|e| anyhow::anyhow!("listing the picked folder: {e:?}"))?;
    let mesh = root_names
        .iter()
        .find(|n| n.to_lowercase().contains("biped_m") && n.to_lowercase().ends_with(".glb"))
        .or_else(|| root_names.iter().find(|n| n.to_lowercase().starts_with("mesh_") && n.to_lowercase().ends_with(".glb")))
        .or_else(|| root_names.iter().find(|n| n.to_lowercase().ends_with(".glb")))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no .glb mesh found directly in the picked folder"))?;
    let has_biped_anims = root_names.iter().any(|n| n.to_lowercase().starts_with("anim_hu_bm_"));

    set_status(&format!("found {mesh}; reading materials..."));
    let materials_dir = FsaAssetReader::subdir(&root, "materials")
        .await
        .map_err(|_| anyhow::anyhow!("no 'materials' subfolder next to {mesh} (same layout `openhl view` uses natively)"))?;
    let mat_names = FsaAssetReader::list_names(&materials_dir).await.map_err(|e| anyhow::anyhow!("listing materials: {e:?}"))?;
    let mat_reader = FsaAssetReader::new(materials_dir.clone());
    let mut json_text = HashMap::new();
    for name in &mat_names {
        if !name.to_lowercase().ends_with(".json") {
            continue;
        }
        let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        if let Ok(text) = read_text(&mat_reader, name).await {
            json_text.insert(stem, text);
        }
    }
    set_status(&format!("{} material files, {} json sidecars; starting the viewer...", mat_names.len(), json_text.len()));

    let animset = has_biped_anims.then(|| viewer::WebAnimSet { name: "biped".into(), ron_text: BIPED_RON.to_owned(), ramp: true });
    let args = viewer::ViewArgs {
        meshes: vec![PathBuf::from(mesh)],
        anims: vec![],
        scale: 1.0,
        zup: false,
        screenshot: None,
        exit_after: None,
        materials: vec![],
        yaw: 34.0,
        pitch: -14.0,
        zoom: 1.4,
        focus_height: Some(0.5),
        animset: None,
        speed_ramp: false,
        screenshot_every: None,
        shots_dir: None,
    };
    viewer::run_web(
        args,
        viewer::WebMeshSource::Fsa(root),
        viewer::WebMaterialsSource::Fsa { dir: materials_dir, manifest: hlmaterial::WasmManifest { names: mat_names, json_text } },
        animset,
    )
}

async fn read_text(reader: &FsaAssetReader, name: &str) -> Result<String, JsValue> {
    let bytes = reader.read_whole(Path::new(name)).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
