use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{DeleteObject, HBITMAP};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::shell::load_thumbnail_hbitmap;

pub const WM_APP_THUMB_READY: u32 = 0x8000 + 2;
const MAX_CACHED_THUMBS: usize = 800;
const MAX_PENDING_JOBS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub path: String,
    pub size: i32,
}

struct ThumbResult {
    key: ThumbKey,
    hbmp: Option<usize>, // stored as usize to be Send across threads
}

struct JobQueue {
    jobs: VecDeque<ThumbKey>,
    closed: bool,
}

pub struct ThumbCache {
    map: HashMap<ThumbKey, HBITMAP>,
    order: VecDeque<ThumbKey>,
    in_flight: HashSet<ThumbKey>,
    failed: HashSet<ThumbKey>,
    queue: Arc<Mutex<JobQueue>>,
    rx: Receiver<ThumbResult>,
    _tx_keep: Sender<ThumbResult>,
    workers: Vec<JoinHandle<()>>,
}

impl ThumbCache {
    pub fn new(hwnd: HWND) -> Self {
        let hwnd_raw = hwnd as usize;
        let (tx, rx) = mpsc::channel::<ThumbResult>();
        let queue = Arc::new(Mutex::new(JobQueue {
            jobs: VecDeque::new(),
            closed: false,
        }));
        let mut workers = Vec::with_capacity(2);

        for _ in 0..2 {
            let q = Arc::clone(&queue);
            let tx_w = tx.clone();
            workers.push(thread::spawn(move || {
                let co_ok = unsafe {
                    CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0
                };
                loop {
                    let job = {
                        let mut guard = q.lock().unwrap();
                        if guard.closed {
                            break;
                        }
                        guard.jobs.pop_back()
                    };
                    let Some(key) = job else {
                        thread::sleep(std::time::Duration::from_millis(12));
                        continue;
                    };
                    let hbmp = load_thumbnail_hbitmap(&key.path, key.size).map(|h| h as usize);
                    if let Err(err) = tx_w.send(ThumbResult { key, hbmp }) {
                        if let Some(raw) = err.0.hbmp {
                            unsafe {
                                DeleteObject(raw as *mut _);
                            }
                        }
                        break;
                    }
                    if !q.lock().unwrap().closed {
                        unsafe {
                            PostMessageW(hwnd_raw as HWND, WM_APP_THUMB_READY, 0, 0);
                        }
                    }
                }
                if co_ok {
                    unsafe {
                        CoUninitialize();
                    }
                }
            }));
        }

        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            in_flight: HashSet::new(),
            failed: HashSet::new(),
            queue,
            rx,
            _tx_keep: tx,
            workers,
        }
    }

    pub fn drain_ready(&mut self) -> bool {
        let mut any = false;
        while let Ok(res) = self.rx.try_recv() {
            any = true;
            self.in_flight.remove(&res.key);
            if let Some(raw) = res.hbmp {
                let hbmp = raw as HBITMAP;
                if let Some(old) = self.map.insert(res.key.clone(), hbmp) {
                    unsafe {
                        DeleteObject(old as *mut _);
                    }
                } else {
                    self.order.push_back(res.key);
                    self.evict_if_needed();
                }
            } else {
                if self.failed.len() > 2000 {
                    self.failed.clear();
                }
                self.failed.insert(res.key);
            }
        }
        any
    }

    pub fn get_or_request(&mut self, path: &str, size: i32) -> Option<HBITMAP> {
        let key = ThumbKey {
            path: path.to_string(),
            size,
        };
        if let Some(&hbmp) = self.map.get(&key) {
            return Some(hbmp);
        }
        if self.in_flight.contains(&key) || self.failed.contains(&key) {
            return None;
        }
        let mut q = self.queue.lock().unwrap();
        if q.jobs.len() >= MAX_PENDING_JOBS {
            if let Some(dropped) = q.jobs.pop_front() {
                self.in_flight.remove(&dropped);
            }
        }
        self.in_flight.insert(key.clone());
        q.jobs.push_back(key);
        None
    }

    fn evict_if_needed(&mut self) {
        while self.order.len() > MAX_CACHED_THUMBS {
            if let Some(oldest) = self.order.pop_front() {
                if let Some(hbmp) = self.map.remove(&oldest) {
                    unsafe {
                        DeleteObject(hbmp as *mut _);
                    }
                }
            }
        }
    }
}

impl Drop for ThumbCache {
    fn drop(&mut self) {
        {
            let mut q = self.queue.lock().unwrap();
            q.closed = true;
            q.jobs.clear();
        }
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
        while let Ok(res) = self.rx.try_recv() {
            if let Some(raw) = res.hbmp {
                unsafe {
                    DeleteObject(raw as *mut _);
                }
            }
        }
        for (_, hbmp) in self.map.drain() {
            unsafe {
                DeleteObject(hbmp as *mut _);
            }
        }
    }
}
