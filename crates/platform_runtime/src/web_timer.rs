//! Cooperative browser timer yielding to the JS event loop on `wasm32`.

use wasm_bindgen::{JsCast, closure::Closure};
use wasm_bindgen_futures::JsFuture;

/// Yields control to the browser event loop for approximately `ms` milliseconds.
pub async fn sleep_ms(ms: i32) {
    let clamped = ms.max(0);
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        if let Some(window) = web_sys::window() {
            let resolve_cb = resolve.clone();
            let callback = Closure::once_into_js(move || {
                drop(resolve_cb.call0(&wasm_bindgen::JsValue::NULL));
            });
            if window
                .set_timeout_with_callback_and_timeout_and_arguments_0(
                    callback.unchecked_ref(),
                    clamped,
                )
                .is_err()
            {
                drop(resolve.call0(&wasm_bindgen::JsValue::NULL));
            }
        } else {
            drop(resolve.call0(&wasm_bindgen::JsValue::NULL));
        }
    });
    drop(JsFuture::from(promise).await);
}
