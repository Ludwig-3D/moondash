use crate::Moondash;
use slint::{
    ComponentHandle, Weak,
    winit_030::{
        CustomApplicationHandler, EventResult, WinitWindowAccessor,
        winit::{
            event::{DeviceId, TouchPhase, WindowEvent},
            event_loop::{ActiveEventLoop, OwnedDisplayHandle},
            raw_window_handle::{
                HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
            },
        },
    },
};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::Backend,
    delegate_noop,
    protocol::{wl_pointer, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_pinch_v1 as pinch, zwp_pointer_gestures_v1 as gestures,
};

#[derive(Clone, Default)]
pub struct Trackpad(Rc<RefCell<Option<Weak<Moondash>>>>);

impl Trackpad {
    pub fn attach(&self, ui: &Moondash) {
        self.0.borrow_mut().replace(ui.as_weak());
    }

    pub fn handler(&self) -> impl CustomApplicationHandler + 'static {
        Handler {
            ui: self.clone(),
            wayland: None,
        }
    }

    fn ui(&self) -> Option<Moondash> {
        self.0.borrow().as_ref()?.upgrade()
    }
}

struct Handler {
    ui: Trackpad,
    wayland: Option<Wayland>,
}

impl CustomApplicationHandler for Handler {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) -> EventResult {
        if self.wayland.is_none() {
            self.wayland = Wayland::new(event_loop.owned_display_handle(), self.ui.clone());
        }
        EventResult::Propagate
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) -> EventResult {
        if let Some(wayland) = &mut self.wayland {
            // Winit reads from the shared socket. Only dispatch our own queue.
            if wayland.queue.dispatch_pending(&mut wayland.input).is_err() {
                self.wayland = None;
            } else {
                let _ = wayland.connection.flush();
                if let Some(ui) = self.ui.ui() {
                    for (phase, delta) in wayland.input.events.drain(..) {
                        let _ = ui.window().dispatch_winit_window_event(
                            event_loop,
                            &WindowEvent::PinchGesture {
                                device_id: DeviceId::dummy(),
                                delta,
                                phase,
                            },
                        );
                    }
                } else {
                    wayland.input.events.clear();
                }
            }
        }
        EventResult::Propagate
    }
}

struct Wayland {
    connection: Connection,
    queue: EventQueue<Input>,
    input: Input,
    _display: OwnedDisplayHandle,
}

impl Wayland {
    fn new(display: OwnedDisplayHandle, ui: Trackpad) -> Option<Self> {
        let RawDisplayHandle::Wayland(handle) = display.display_handle().ok()?.as_raw() else {
            return None;
        };
        // The owned Winit handle keeps the display alive until the guest queue and proxies are dropped.
        let connection = Connection::from_backend(unsafe {
            Backend::from_foreign_display(handle.display.as_ptr().cast())
        });
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        Some(Self {
            connection,
            queue,
            input: Input {
                ui,
                manager: None,
                seats: HashMap::new(),
                gesture: None,
                events: Vec::new(),
            },
            _display: display,
        })
    }
}

impl Drop for Wayland {
    fn drop(&mut self) {
        self.input.seats.clear();
        if let Some(manager) = self.input.manager.take()
            && manager.version() >= 2
        {
            manager.release();
        }
        let _ = self.connection.flush();
    }
}

struct Seat {
    object: wl_seat::WlSeat,
    has_pointer: bool,
    pointer: Option<wl_pointer::WlPointer>,
    pinch: Option<pinch::ZwpPointerGesturePinchV1>,
}

impl Seat {
    fn release_pointer(&mut self) {
        if let Some(gesture) = self.pinch.take() {
            gesture.destroy();
        }
        if let Some(pointer) = self.pointer.take()
            && pointer.version() >= 3
        {
            pointer.release();
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.release_pointer();
        if self.object.version() >= 5 {
            self.object.release();
        }
    }
}

struct Input {
    ui: Trackpad,
    manager: Option<gestures::ZwpPointerGesturesV1>,
    seats: HashMap<u32, Seat>,
    gesture: Option<(u32, f64)>,
    events: Vec<(TouchPhase, f64)>,
}

impl Input {
    fn attach_pinch(&mut self, id: u32, queue: &QueueHandle<Self>) {
        if let Some(manager) = &self.manager
            && let Some(seat) = self.seats.get_mut(&id)
            && seat.has_pointer
            && seat.pinch.is_none()
        {
            let pointer = seat
                .pointer
                .get_or_insert_with(|| seat.object.get_pointer(queue, ()));
            seat.pinch = Some(manager.get_pinch_gesture(pointer, queue, id));
        }
    }

    fn finish(&mut self, id: u32, phase: TouchPhase) {
        if self.gesture.is_some_and(|(seat, _)| seat == id) {
            self.gesture = None;
            self.events.push((phase, 0.));
        }
    }

    fn mesh_has_surface(&self, surface: &wl_surface::WlSurface) -> bool {
        let Some(ui) = self.ui.ui() else { return false };
        if !ui.get_tool_mesh_3d_open() || ui.get_locked() || ui.get_sleeping() {
            return false;
        }
        ui.window().with_winit_window(|window| {
            matches!(
                window.window_handle().map(|handle| handle.as_raw()),
                Ok(RawWindowHandle::Wayland(handle)) if handle.surface.as_ptr() == surface.id().as_ptr().cast()
            )
        }).unwrap_or(false)
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Input {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == gestures::ZwpPointerGesturesV1::interface().name
                && state.manager.is_none() =>
            {
                state.manager = Some(registry.bind(name, version.min(2), queue, ()));
                for id in state.seats.keys().copied().collect::<Vec<_>>() {
                    state.attach_pinch(id, queue);
                }
            }
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == wl_seat::WlSeat::interface().name => {
                state.seats.insert(
                    name,
                    Seat {
                        object: registry.bind(name, version.min(5), queue, name),
                        has_pointer: false,
                        pointer: None,
                        pinch: None,
                    },
                );
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.finish(name, TouchPhase::Cancelled);
                state.seats.remove(&name);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, u32> for Input {
    fn event(
        state: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        id: &u32,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
            && let Some(seat) = state.seats.get_mut(id)
        {
            seat.has_pointer = capabilities.contains(wl_seat::Capability::Pointer);
            if seat.has_pointer {
                state.attach_pinch(*id, queue);
            } else {
                seat.release_pointer();
                state.finish(*id, TouchPhase::Cancelled);
            }
        }
    }
}

impl Dispatch<pinch::ZwpPointerGesturePinchV1, u32> for Input {
    fn event(
        state: &mut Self,
        _: &pinch::ZwpPointerGesturePinchV1,
        event: pinch::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            pinch::Event::Begin { surface, .. }
                if state.gesture.is_none() && state.mesh_has_surface(&surface) =>
            {
                state.gesture = Some((*id, 1.));
                state.events.push((TouchPhase::Started, 0.));
            }
            pinch::Event::Update { scale, .. }
                if scale.is_finite()
                    && scale > 0.
                    && let Some((seat, previous)) = &mut state.gesture
                    && seat == id =>
            {
                // Wayland reports scale since Begin. Winit's event expects an incremental multiplier.
                state
                    .events
                    .push((TouchPhase::Moved, scale / *previous - 1.));
                *previous = scale;
            }
            pinch::Event::End { cancelled, .. } => state.finish(
                *id,
                if cancelled == 0 {
                    TouchPhase::Ended
                } else {
                    TouchPhase::Cancelled
                },
            ),
            _ => {}
        }
    }
}

delegate_noop!(Input: ignore wl_pointer::WlPointer);
delegate_noop!(Input: ignore gestures::ZwpPointerGesturesV1);
