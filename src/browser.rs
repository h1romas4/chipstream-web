//! Browser input, file-drop listeners, and gesture-gated audio controls.
//!
//! Browser gestures start the shared song and effect output. Listeners
//! publish requests to shared controls; the Bevy app handles file loading and
//! playback state on subsequent updates.

use std::rc::Rc;

use bevy::prelude::Vec2;
use chipstream_bevy::WebAudio;
use chipstream_web::sfx;
use wasm_bindgen::{JsCast, closure::Closure};
use web_sys::{DragEvent, HtmlElement, KeyboardEvent, MouseEvent};

use crate::{Controls, input, playlist::dropped_file_kind};

/// Install the canvas, keyboard, and file-drop event handlers.
///
/// The start prompt takes precedence over the panel and practice button.
/// Keyboard focus on the panel suppresses playback shortcuts.
pub(super) fn install_controls(audio: WebAudio, controls: Rc<Controls>) -> Result<(), String> {
    let document = web_sys::window()
        .and_then(|window| window.document())
        .ok_or("Document is unavailable")?;
    let canvas = document
        .get_element_by_id("demo-canvas")
        .ok_or("Canvas is missing")?
        .dyn_into::<HtmlElement>()
        .map_err(|_| "Canvas is not an HTML element")?;
    if canvas.has_attribute("data-isolation-failed") {
        return Err("Shared memory requires cross-origin isolation".into());
    }
    let on_pointer = Closure::<dyn FnMut(web_sys::Event)>::new({
        let audio = audio.clone();
        let controls = controls.clone();
        let canvas = canvas.clone();
        move |event: web_sys::Event| {
            let Some(pointer) = event.dyn_ref::<MouseEvent>() else {
                let error = "Unexpected canvas pointer event";
                web_sys::console::error_1(&error.into());
                *controls.error.borrow_mut() = Some(error.into());
                return;
            };
            let position = Vec2::new(pointer.client_x() as f32, pointer.client_y() as f32);
            let start_bounds =
                (!controls.started.get() && controls.enabled.get() && !controls.loading_file.get())
                    .then(|| controls.start_bounds.get())
                    .flatten();
            let practice_area = controls
                .mute
                .borrow()
                .focused()
                .is_some()
                .then(|| controls.practice_tap_area.get())
                .flatten();
            match input::pointer_target(
                position,
                start_bounds,
                practice_area,
                controls.panel_bounds.get(),
            ) {
                input::PointerTarget::Start => {
                    event.prevent_default();
                    event.stop_immediate_propagation();
                    if pointer.button() == 0 {
                        if let Err(error) = canvas.focus() {
                            web_sys::console::error_1(&error);
                        }
                        controls.panel_has_focus.set(false);
                        controls.clear_panel_focus.set(true);
                        toggle_audio(&audio, &controls);
                    }
                    return;
                }
                input::PointerTarget::Practice => {
                    event.prevent_default();
                    event.stop_immediate_propagation();
                    if pointer.button() == 0 {
                        start_effect_audio(&audio, &controls);
                        controls.practice_tap.set(true);
                    }
                    return;
                }
                input::PointerTarget::Panel => return,
                input::PointerTarget::Scene => {}
            }
            controls.panel_has_focus.set(false);
            controls.clear_panel_focus.set(true);
            if input::pointer_starts_or_resumes(controls.running.get(), controls.ended.get()) {
                toggle_audio(&audio, &controls);
            }
            start_effect_audio(&audio, &controls);
        }
    });
    canvas
        .add_event_listener_with_callback("pointerdown", on_pointer.as_ref().unchecked_ref())
        .map_err(|error| format!("Failed to install pointer control: {error:?}"))?;
    on_pointer.forget();
    let on_key = Closure::<dyn FnMut(KeyboardEvent)>::new({
        let audio = audio.clone();
        let controls = controls.clone();
        move |event: KeyboardEvent| {
            if event.repeat() {
                return;
            }
            if matches!(event.code().as_str(), "KeyW" | "KeyA" | "KeyS" | "KeyD") {
                start_effect_audio(&audio, &controls);
            }
            if event.code() == "Space" {
                event.prevent_default();
                if !controls.panel_has_focus.get() {
                    toggle_audio(&audio, &controls);
                }
            }
        }
    });
    canvas
        .add_event_listener_with_callback("keydown", on_key.as_ref().unchecked_ref())
        .map_err(|error| format!("Failed to install keyboard control: {error:?}"))?;
    on_key.forget();
    let on_next = Closure::<dyn FnMut(KeyboardEvent)>::new({
        let controls = controls.clone();
        move |event: KeyboardEvent| {
            if event.repeat()
                || event.key() != "ArrowRight"
                || event.alt_key()
                || event.ctrl_key()
                || event.meta_key()
                || event.shift_key()
                || !controls.has_next.get()
                || controls.panel_has_focus.get()
            {
                return;
            }
            if let Some(target) = event
                .target()
                .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            {
                match target
                    .closest("input, textarea, select, button, [contenteditable], [role='slider']")
                {
                    Ok(Some(_)) => return,
                    Ok(None) => {}
                    Err(error) => {
                        web_sys::console::error_1(&error);
                        return;
                    }
                }
            }
            event.prevent_default();
            match audio.start() {
                Ok(()) => {
                    controls.output_running.set(true);
                    controls.output_paused.set(false);
                    controls.error.borrow_mut().take();
                    controls.next_requested.set(true);
                }
                Err(error) => {
                    web_sys::console::error_1(&error.clone().into());
                    *controls.error.borrow_mut() = Some(error);
                }
            }
        }
    });
    document
        .add_event_listener_with_callback("keydown", on_next.as_ref().unchecked_ref())
        .map_err(|error| format!("Failed to install next-track control: {error:?}"))?;
    on_next.forget();
    install_file_drop(&document, controls)?;
    Ok(())
}

/// Start the shared output for effects without resuming a paused song.
fn start_effect_audio(audio: &WebAudio, controls: &Controls) {
    if controls.output_running.get()
        || !sfx::effects_allowed(
            controls.started.get(),
            controls.running.get(),
            controls.ended.get(),
            controls.output_paused.get(),
        )
    {
        return;
    }
    match audio.start() {
        Ok(()) => controls.output_running.set(true),
        Err(error) => {
            let error = format!("Could not start effect audio: {error}");
            web_sys::console::error_1(&error.clone().into());
            *controls.error.borrow_mut() = Some(error);
        }
    }
}

/// Capture dropped files and hand them to the player update loop.
///
/// A new drop invalidates the in-flight current-file load before replacing the
/// pending list, so its result cannot overwrite the new selection.
fn install_file_drop(document: &web_sys::Document, controls: Rc<Controls>) -> Result<(), String> {
    let on_dragover = Closure::<dyn FnMut(DragEvent)>::new(|event: DragEvent| {
        event.prevent_default();
    });
    document
        .add_event_listener_with_callback("dragover", on_dragover.as_ref().unchecked_ref())
        .map_err(|error| format!("Failed to install drag control: {error:?}"))?;
    on_dragover.forget();
    let on_drop = Closure::<dyn FnMut(DragEvent)>::new(move |event: DragEvent| {
        event.prevent_default();
        let files = event
            .data_transfer()
            .and_then(|transfer| transfer.files())
            .filter(|files| files.length() > 0);
        let Some(files) = files else {
            *controls.error.borrow_mut() =
                Some("Drop one or more VGM, VGZ, MDX, XGM, or S98 files".into());
            return;
        };
        let mut dropped = Vec::with_capacity(files.length() as usize);
        for index in 0..files.length() {
            let Some(file) = files.get(index) else {
                *controls.error.borrow_mut() = Some("Could not read the dropped file list".into());
                return;
            };
            if dropped_file_kind(&file.name()).is_some() {
                dropped.push(file);
            }
        }
        if dropped.is_empty() {
            return;
        }
        controls
            .file_generation
            .set(controls.file_generation.get().wrapping_add(1));
        controls.loading_file.set(true);
        controls.enabled.set(false);
        controls.error.borrow_mut().take();
        controls.dropped_file.borrow_mut().take();
        controls.next_requested.set(false);
        *controls.dropped_files.borrow_mut() = Some(dropped);
    });
    document
        .add_event_listener_with_callback("drop", on_drop.as_ref().unchecked_ref())
        .map_err(|error| format!("Failed to install drop control: {error:?}"))?;
    on_drop.forget();
    Ok(())
}

/// Start, pause, or resume output and request song startup when needed.
fn toggle_audio(audio: &WebAudio, controls: &Controls) {
    if !controls.enabled.get() {
        return;
    }
    let ended = controls.ended.get();
    let result = if controls.running.get() && !ended {
        audio.pause().map(|()| false)
    } else {
        audio.start().map(|()| true)
    };
    match result {
        Ok(running) => {
            controls.output_running.set(running);
            controls.output_paused.set(!running);
            if running && (!controls.started.get() || ended) {
                controls.ended.set(false);
                controls.started.set(true);
                controls.start_requested.set(true);
            }
            controls.error.borrow_mut().take();
            controls.running.set(running);
        }
        Err(error) => {
            web_sys::console::error_1(&error.clone().into());
            *controls.error.borrow_mut() = Some(error);
        }
    }
}
