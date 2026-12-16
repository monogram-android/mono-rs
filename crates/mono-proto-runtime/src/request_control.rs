//! Request cancellation independent of the lifetime of a client or socket lane.
use crate::collections::{HashMap, HashMapExt};
use crate::scheduler::GateQueue;
use crate::tcp::ConnectionControl;
use mono_proto_transport::Error;
use parking_lot::Mutex;
use std::cell::RefCell;
use std::net::TcpStream;
use std::sync::{
    Arc, LazyLock,
    atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(1);
static REQUESTS: LazyLock<Mutex<HashMap<u64, Arc<ConnectionControl>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static PROMOTIONS: LazyLock<Mutex<HashMap<u64, u8>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static GATE_WAKES: LazyLock<Mutex<HashMap<u64, Vec<Arc<GateQueue>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static CONDVAR_WAKES: LazyLock<Mutex<HashMap<u64, Vec<Arc<parking_lot::Condvar>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
thread_local! {
    static CURRENT: RefCell<(u64, Option<Arc<ConnectionControl>>)> = const { RefCell::new((0, None)) };
    static SHARED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn create() -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    REQUESTS
        .lock()
        .insert(id, Arc::new(ConnectionControl::default()));
    id
}

/// Returns the previous binding for coroutine ThreadContextElement restoration.
pub fn bind(id: u64) -> u64 {
    let control = if id == 0 {
        None
    } else {
        Some(REQUESTS.lock().get(&id).cloned().unwrap_or_else(|| {
            let closed = Arc::new(ConnectionControl::default());
            closed.close();
            closed
        }))
    };
    CURRENT.with(|cell| cell.replace((id, control)).0)
}

pub fn current_id() -> u64 {
    CURRENT.with(|cell| cell.borrow().0)
}

pub fn with_shared_binding<T>(id: u64, body: impl FnOnce() -> T) -> T {
    struct Restore(u64, bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            bind(self.0);
            SHARED.with(|cell| cell.set(self.1));
        }
    }
    let _restore = Restore(bind(id), SHARED.with(|cell| cell.replace(true)));
    body()
}

pub fn cancel(id: u64) {
    let control = REQUESTS.lock().get(&id).cloned();
    if let Some(control) = control {
        control.close();
        wake_gates(id);
    }
}

pub fn release(id: u64) {
    REQUESTS.lock().remove(&id);
    PROMOTIONS.lock().remove(&id);
}

pub fn promote(id: u64, class: crate::request_class::RequestClass) {
    if !REQUESTS.lock().contains_key(&id) {
        return;
    }
    {
        let mut promotions = PROMOTIONS.lock();
        if let Some(current) = promotions
            .get(&id)
            .and_then(|bits| crate::request_class::RequestClass::from_bits(*bits))
            && class.priority() >= current.priority()
        {
            return;
        }
        promotions.insert(id, class.bits());
    }
    wake_gates(id);
}

pub struct GateWakeRegistration {
    id: u64,
    gate: Arc<GateQueue>,
}

pub(crate) fn wake_gate_on_request_change(gate: &Arc<GateQueue>) -> Option<GateWakeRegistration> {
    let id = current_id();
    if id == 0 {
        return None;
    }
    GATE_WAKES.lock().entry(id).or_default().push(gate.clone());
    Some(GateWakeRegistration {
        id,
        gate: gate.clone(),
    })
}

impl Drop for GateWakeRegistration {
    fn drop(&mut self) {
        let mut registrations = GATE_WAKES.lock();
        if let Some(gates) = registrations.get_mut(&self.id) {
            if let Some(index) = gates.iter().position(|gate| Arc::ptr_eq(gate, &self.gate)) {
                gates.swap_remove(index);
            }
            if gates.is_empty() {
                registrations.remove(&self.id);
            }
        }
    }
}

pub struct CondvarWakeRegistration {
    id: u64,
    wake: Arc<parking_lot::Condvar>,
}

pub(crate) fn wake_condvar_on_request_change(
    wake: &Arc<parking_lot::Condvar>,
) -> Option<CondvarWakeRegistration> {
    let id = current_id();
    if id == 0 {
        return None;
    }
    CONDVAR_WAKES
        .lock()
        .entry(id)
        .or_default()
        .push(Arc::clone(wake));
    Some(CondvarWakeRegistration {
        id,
        wake: Arc::clone(wake),
    })
}

impl Drop for CondvarWakeRegistration {
    fn drop(&mut self) {
        let mut registrations = CONDVAR_WAKES.lock();
        if let Some(list) = registrations.get_mut(&self.id) {
            if let Some(index) = list.iter().position(|cv| Arc::ptr_eq(cv, &self.wake)) {
                list.swap_remove(index);
            }
            if list.is_empty() {
                registrations.remove(&self.id);
            }
        }
    }
}

fn wake_gates(id: u64) {
    let gates = GATE_WAKES.lock().get(&id).cloned().unwrap_or_default();
    for gate in gates {
        gate.request_changed();
    }
    let wakes = CONDVAR_WAKES.lock().get(&id).cloned().unwrap_or_default();
    for wake in wakes {
        wake.notify_all();
    }
}

pub fn promoted_class() -> Option<crate::request_class::RequestClass> {
    let id = current_id();
    if id == 0 {
        return None;
    }
    PROMOTIONS
        .lock()
        .get(&id)
        .and_then(|bits| crate::request_class::RequestClass::from_bits(*bits))
}

pub fn detach_sockets() {
    // A finished parallel lane must not unregister the other lane's socket.
    if SHARED.with(|cell| cell.get()) {
        return;
    }
    CURRENT.with(|cell| {
        if let Some(control) = &cell.borrow().1 {
            control.detach_sockets();
        }
    });
}

pub(crate) fn detach_socket(stream: &Arc<TcpStream>) -> Result<(), Error> {
    CURRENT
        .with(|cell| match &cell.borrow().1 {
            Some(control) => control.detach_socket(stream),
            None => Ok(()),
        })
        .map_err(|_| Error::Connection("request cancelled".into()))
}

pub fn check() -> Result<(), Error> {
    while_active(|| ())
}

pub fn while_active<T>(operation: impl FnOnce() -> T) -> Result<T, Error> {
    CURRENT
        .with(|cell| match &cell.borrow().1 {
            Some(control) => control.while_open(operation),
            None => Ok(operation()),
        })
        .map_err(|_| Error::Connection("request cancelled".into()))
}

pub fn register(stream: &Arc<TcpStream>) -> Result<(), Error> {
    CURRENT
        .with(|cell| match &cell.borrow().1 {
            Some(control) => control.register(stream),
            None => Ok(()),
        })
        .map_err(|_| Error::Connection("request cancelled".into()))
}

#[cfg(test)]
#[path = "../tests/unit/request_control_tests.rs"]
mod tests;
