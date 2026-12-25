// SPDX-License-Identifier: BSD-3-Clause
//! Adapter for Toolkit's asynchronous zbus callbacks to the existing local
//! compositor EventLoop. Rc-owned scene/service state never crosses threads.
use lawn_toolkit::base::event_loop::{EventLoop, LoopHandle};
use std::{
    any::Any,
    cell::RefCell,
    collections::BTreeMap,
    marker::PhantomData,
    rc::{Rc, Weak},
    sync::atomic::{AtomicU64, Ordering},
};
thread_local! {static ENDPOINTS:RefCell<BTreeMap<u64,Weak<dyn Any>>>=RefCell::default();}
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
pub struct LocalEndpoint<T: 'static> {
    id: u64,
    handle: LoopHandle,
    _local: PhantomData<Rc<T>>,
}
pub struct LocalProxy<T: 'static> {
    id: u64,
    handle: LoopHandle,
    _type: PhantomData<fn() -> T>,
}
impl<T: 'static> Clone for LocalProxy<T> {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            handle: self.handle.clone(),
            _type: PhantomData,
        }
    }
}
impl<T: 'static> LocalEndpoint<T> {
    pub fn register(value: &Rc<T>, ev: &EventLoop) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let erased: Rc<dyn Any> = value.clone();
        ENDPOINTS.with(|endpoints| {
            endpoints.borrow_mut().insert(id, Rc::downgrade(&erased));
        });
        Self {
            id,
            handle: ev.handle(),
            _local: PhantomData,
        }
    }
    pub fn proxy(&self) -> LocalProxy<T> {
        LocalProxy {
            id: self.id,
            handle: self.handle.clone(),
            _type: PhantomData,
        }
    }
}
impl<T: 'static> Drop for LocalEndpoint<T> {
    fn drop(&mut self) {
        ENDPOINTS.with(|endpoints| {
            endpoints.borrow_mut().remove(&self.id);
        });
    }
}
fn resolve<T: 'static>(id: u64) -> Option<Rc<T>> {
    ENDPOINTS
        .with(|endpoints| endpoints.borrow().get(&id).and_then(Weak::upgrade))
        .and_then(|value| value.downcast::<T>().ok())
}
impl<T: 'static> LocalProxy<T> {
    pub fn post(&self, action: impl FnOnce(Rc<T>) + Send + 'static) -> bool {
        let id = self.id;
        self.handle.post(move |_| {
            if let Some(value) = resolve::<T>(id) {
                action(value);
            }
        })
    }
    pub async fn call<R: Send + 'static>(
        &self,
        action: impl FnOnce(Rc<T>) -> R + Send + 'static,
    ) -> Option<R> {
        let (send, receive) = async_channel::bounded(1);
        let id = self.id;
        if !self.handle.post(move |_| {
            if let Some(value) = resolve::<T>(id) {
                let _ = send.try_send(action(value));
            }
        }) {
            return None;
        }
        receive.recv().await.ok()
    }
}
