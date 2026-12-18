use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use gemdive_core::{InterruptReason, StopLatch};

use crate::InputError;

/// Physical pointer movement threshold (in display points) that triggers
/// immediate takeover while the input gate is open.
pub const PHYSICAL_MOVE_THRESHOLD_PX: f64 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorEvent {
    Interrupt { reason: InterruptReason, epoch: u64 },
    ToggleStandby,
    ActivateFromHold,
    DeactivateFromHold,
}

/// Global input watcher running on a dedicated OS thread outside the UI and
/// Tokio runtimes.
pub struct TakeoverMonitor {
    active: bool,
    #[cfg(target_os = "macos")]
    run_loop: Arc<std::sync::atomic::AtomicPtr<std::ffi::c_void>>,
    #[cfg(target_os = "macos")]
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TakeoverMonitor {
    /// Returns `true` when running as an active (non-listen-only) event tap,
    /// which delivers keyboard shortcuts under Accessibility and can consume them.
    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn start<F>(
        latch: StopLatch,
        hold_mode: Arc<AtomicBool>,
        on_event: F,
    ) -> Result<Self, InputError>
    where
        F: Fn(MonitorEvent) + Send + Sync + 'static,
    {
        #[cfg(target_os = "macos")]
        {
            macos::start(latch, hold_mode, Arc::new(on_event))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (latch, hold_mode, on_event);
            Ok(Self { active: false })
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for TakeoverMonitor {
    fn drop(&mut self) {
        let ptr = self.run_loop.load(std::sync::atomic::Ordering::Acquire);
        if !ptr.is_null() {
            unsafe {
                core_foundation::runloop::CFRunLoopStop(ptr as _);
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
    use std::sync::{mpsc, Arc};

    use core_foundation::base::TCFType;
    use core_foundation::runloop::{kCFRunLoopCommonModes, CFRunLoop};
    use core_graphics::event::{
        CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
        CGEventType, CallbackResult, EventField, KeyCode,
    };
    use gemdive_core::{InterruptReason, StopLatch};

    use super::{MonitorEvent, TakeoverMonitor, PHYSICAL_MOVE_THRESHOLD_PX};
    use crate::{InputError, AGENT_EVENT_TAG};

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventTapEnable(tap: *const c_void, enable: bool);
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }

    pub fn start(
        latch: StopLatch,
        hold_mode: Arc<AtomicBool>,
        on_event: Arc<dyn Fn(MonitorEvent) + Send + Sync>,
    ) -> Result<TakeoverMonitor, InputError> {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<bool, InputError>>(1);
        let run_loop_ptr = Arc::new(AtomicPtr::new(std::ptr::null_mut()));
        let run_loop_for_thread = Arc::clone(&run_loop_ptr);
        let prefer_active = unsafe { AXIsProcessTrusted() };

        let thread = std::thread::Builder::new()
            .name("gemdive-event-tap".into())
            .spawn(move || {
                let port_ptr = Arc::new(AtomicPtr::new(std::ptr::null_mut::<c_void>()));
                let events = vec![
                    CGEventType::KeyDown,
                    CGEventType::KeyUp,
                    CGEventType::FlagsChanged,
                    CGEventType::MouseMoved,
                    CGEventType::LeftMouseDown,
                    CGEventType::RightMouseDown,
                    CGEventType::LeftMouseDragged,
                    CGEventType::RightMouseDragged,
                ];

                let make_tap = |location: CGEventTapLocation,
                                options: CGEventTapOptions,
                                is_active: bool| {
                    let port_for_cb = Arc::clone(&port_ptr);
                    let latch_cb = latch.clone();
                    let hold_cb = Arc::clone(&hold_mode);
                    let on_event_cb = Arc::clone(&on_event);
                    let anchor: Cell<Option<(f64, f64)>> = Cell::new(None);
                    let was_open = Cell::new(false);
                    let hotkey_held = Cell::new(false);

                    unsafe {
                        CGEventTap::new_unchecked(
                            location,
                            CGEventTapPlacement::HeadInsertEventTap,
                            options,
                            events.clone(),
                            move |_proxy, kind, event| {
                                if matches!(
                                    kind,
                                    CGEventType::TapDisabledByTimeout
                                        | CGEventType::TapDisabledByUserInput
                                ) {
                                    let p = port_for_cb.load(Ordering::Acquire);
                                    if !p.is_null() {
                                        CGEventTapEnable(p, true);
                                    }
                                    return CallbackResult::Keep;
                                }

                                // Ignore events generated by GemDive itself.
                                if event
                                    .get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA)
                                    == AGENT_EVENT_TAG
                                {
                                    return CallbackResult::Keep;
                                }

                                let open = latch_cb.is_open();
                                if !open {
                                    was_open.set(false);
                                    anchor.set(None);
                                }

                                match kind {
                                    CGEventType::KeyDown => {
                                        let code = event.get_integer_value_field(
                                            EventField::KEYBOARD_EVENT_KEYCODE,
                                        ) as u16;
                                        let is_repeat = event.get_integer_value_field(
                                            EventField::KEYBOARD_EVENT_AUTOREPEAT,
                                        ) != 0;
                                        let flags = event.get_flags();

                                        if code == KeyCode::ESCAPE {
                                            if !is_repeat {
                                                let epoch = latch_cb.trip();
                                                on_event_cb(MonitorEvent::Interrupt {
                                                    reason: InterruptReason::Escape,
                                                    epoch,
                                                });
                                            }
                                        } else if code == KeyCode::SPACE
                                            && flags.contains(CGEventFlags::CGEventFlagControl)
                                            && !flags.intersects(
                                                CGEventFlags::CGEventFlagCommand
                                                    | CGEventFlags::CGEventFlagAlternate
                                                    | CGEventFlags::CGEventFlagShift,
                                            )
                                        {
                                            if !is_repeat {
                                                if hold_cb.load(Ordering::Relaxed) {
                                                    hotkey_held.set(true);
                                                    on_event_cb(MonitorEvent::ActivateFromHold);
                                                } else {
                                                    on_event_cb(MonitorEvent::ToggleStandby);
                                                }
                                            }
                                            if is_active {
                                                return CallbackResult::Drop;
                                            }
                                        } else if open {
                                            let epoch = latch_cb.trip();
                                            on_event_cb(MonitorEvent::Interrupt {
                                                reason: InterruptReason::PhysicalKey,
                                                epoch,
                                            });
                                        }
                                    }
                                    CGEventType::KeyUp if hotkey_held.get() => {
                                        let code = event.get_integer_value_field(
                                            EventField::KEYBOARD_EVENT_KEYCODE,
                                        ) as u16;
                                        if code == KeyCode::SPACE {
                                            hotkey_held.set(false);
                                            on_event_cb(MonitorEvent::DeactivateFromHold);
                                            if is_active {
                                                return CallbackResult::Drop;
                                            }
                                        }
                                    }
                                    CGEventType::FlagsChanged if hotkey_held.get() => {
                                        let flags = event.get_flags();
                                        if !flags.contains(CGEventFlags::CGEventFlagControl) {
                                            hotkey_held.set(false);
                                            on_event_cb(MonitorEvent::DeactivateFromHold);
                                        }
                                    }
                                    CGEventType::LeftMouseDown | CGEventType::RightMouseDown
                                        if open =>
                                    {
                                        let epoch = latch_cb.trip();
                                        on_event_cb(MonitorEvent::Interrupt {
                                            reason: InterruptReason::PhysicalMouse,
                                            epoch,
                                        });
                                    }
                                    CGEventType::MouseMoved
                                    | CGEventType::LeftMouseDragged
                                    | CGEventType::RightMouseDragged
                                        if open =>
                                    {
                                        let loc = event.location();
                                        if !was_open.get() {
                                            was_open.set(true);
                                            anchor.set(Some((loc.x, loc.y)));
                                        } else if let Some((ax, ay)) = anchor.get() {
                                            if (loc.x - ax).hypot(loc.y - ay)
                                                > PHYSICAL_MOVE_THRESHOLD_PX
                                            {
                                                let epoch = latch_cb.trip();
                                                anchor.set(None);
                                                on_event_cb(MonitorEvent::Interrupt {
                                                    reason: InterruptReason::PhysicalMouse,
                                                    epoch,
                                                });
                                            }
                                        }
                                    }
                                    _ => {}
                                }

                                CallbackResult::Keep
                            },
                        )
                    }
                };

                // Prefer an active Session tap when Accessibility is granted: it receives
                // KeyDown without needing separate Input Monitoring and lets us swallow
                // Ctrl+Space so macOS Input Sources doesn't also switch keyboards.
                let (tap, is_active) = if prefer_active {
                    if let Ok(t) =
                        make_tap(CGEventTapLocation::Session, CGEventTapOptions::Default, true)
                    {
                        (t, true)
                    } else if let Ok(t) =
                        make_tap(CGEventTapLocation::HID, CGEventTapOptions::ListenOnly, false)
                    {
                        (t, false)
                    } else {
                        let _ = ready_tx.send(Err(InputError::EventTapUnavailable));
                        return;
                    }
                } else if let Ok(t) =
                    make_tap(CGEventTapLocation::HID, CGEventTapOptions::ListenOnly, false)
                {
                    (t, false)
                } else {
                    let _ = ready_tx.send(Err(InputError::EventTapUnavailable));
                    return;
                };

                port_ptr.store(
                    tap.mach_port().as_concrete_TypeRef() as *mut c_void,
                    Ordering::Release,
                );

                let Ok(source) = tap.mach_port().create_runloop_source(0) else {
                    let _ = ready_tx.send(Err(InputError::EventTapUnavailable));
                    return;
                };

                let rl = CFRunLoop::get_current();
                run_loop_for_thread.store(rl.as_concrete_TypeRef() as *mut c_void, Ordering::Release);
                unsafe {
                    rl.add_source(&source, kCFRunLoopCommonModes);
                }
                tap.enable();

                let _ = ready_tx.send(Ok(is_active));
                CFRunLoop::run_current();
                run_loop_for_thread.store(std::ptr::null_mut(), Ordering::Release);
                drop(tap);
            })
            .map_err(|_| InputError::EventTapUnavailable)?;

        match ready_rx.recv() {
            Ok(Ok(active)) => Ok(TakeoverMonitor {
                active,
                run_loop: run_loop_ptr,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(InputError::EventTapUnavailable)
            }
        }
    }
}
