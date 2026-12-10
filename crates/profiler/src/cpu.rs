use std::{
    cell::RefCell,
    marker::PhantomData,
    mem,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::SyncSender,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) const MAX_SPANS: usize = 256;

static EPOCH: OnceLock<Instant> = OnceLock::new();
static WORKERS: OnceLock<SyncSender<WorkerSpans>> = OnceLock::new();
static DROPPED_WORKER_SPANS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static THREAD: RefCell<ThreadSpans> = RefCell::new(ThreadSpans::new());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    Rendering,
    Scripts,
    Streaming,
    Networking,
    Ui,
    Others,
}

impl Category {
    pub const ALL: [Self; 6] =
        [Self::Rendering, Self::Scripts, Self::Streaming, Self::Networking, Self::Ui, Self::Others];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rendering => "Rendering",
            Self::Scripts => "Scripts",
            Self::Streaming => "Streaming",
            Self::Networking => "Networking",
            Self::Ui => "User Interface",
            Self::Others => "Others",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Marker {
    Work { name: &'static str, category: Option<Category> },
    Wait { name: &'static str },
}

impl Marker {
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Work { name, .. } | Self::Wait { name } => name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpanKind {
    Work(Category),
    Wait,
}

impl SpanKind {
    #[must_use]
    pub fn is_wait(self) -> bool {
        self == Self::Wait
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub marker: &'static Marker,
    pub start: u64,
    pub duration: u32,
    pub depth: u8,
    pub kind: SpanKind,
}

impl Span {
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.marker.name()
    }

    #[must_use]
    pub fn end(&self) -> u64 {
        self.start.saturating_add(u64::from(self.duration))
    }

    #[must_use]
    pub fn duration(&self) -> Duration {
        Duration::from_nanos(u64::from(self.duration))
    }

    #[must_use]
    pub fn is_wait(&self) -> bool {
        self.kind.is_wait()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CpuFrame {
    spans: Box<[Span]>,
    dropped: u32,
}

impl CpuFrame {
    #[cfg(test)]
    pub(crate) fn new(spans: Vec<Span>) -> Self {
        Self { spans: spans.into(), dropped: 0 }
    }

    pub fn total_work(&self) -> Duration {
        self.spans
            .iter()
            .filter(|span| span.depth == 0 && !span.is_wait())
            .map(Span::duration)
            .sum()
    }

    #[must_use]
    pub fn spans(&self) -> &[Span] {
        &self.spans
    }

    #[must_use]
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    #[must_use]
    pub fn start(&self) -> Option<u64> {
        self.spans.iter().map(|span| span.start).min()
    }

    pub fn end(&self) -> Option<u64> {
        self.spans.iter().map(Span::end).max()
    }
}

#[derive(Debug)]
pub struct WorkerSpans {
    pub thread: Arc<str>,
    pub spans: Box<[Span]>,
}

#[must_use]
pub struct Scope {
    not_send: PhantomData<*const ()>,
}

impl Scope {
    #[inline]
    pub fn enter(marker: &'static Marker) -> Self {
        let start = now();
        THREAD.with_borrow_mut(|thread| thread.open(marker, start));
        Self { not_send: PhantomData }
    }
}

impl Drop for Scope {
    #[inline]
    fn drop(&mut self) {
        let end = now();
        THREAD.with_borrow_mut(|thread| thread.close(end));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Worker,
    Frame,
}

#[derive(Clone, Copy)]
struct Open {
    index: Option<usize>,
    category: Category,
}

struct ThreadSpans {
    role: Role,
    spans: Vec<Span>,
    open: Vec<Open>,
    dropped: u32,
    frame_end: u64,
    name: Option<Arc<str>>,
}

impl ThreadSpans {
    fn new() -> Self {
        Self {
            role: Role::Worker,
            spans: Vec::with_capacity(MAX_SPANS),
            open: Vec::with_capacity(MAX_SPANS),
            dropped: 0,
            frame_end: 0,
            name: None,
        }
    }

    fn open(&mut self, marker: &'static Marker, start: u64) {
        let parent = self.open.last().map_or(Category::Others, |open| open.category);
        let (kind, category) = match *marker {
            Marker::Work { category, .. } => {
                let category = category.unwrap_or(parent);
                (SpanKind::Work(category), category)
            }
            Marker::Wait { .. } => (SpanKind::Wait, parent),
        };
        let depth = u8::try_from(self.open.len()).unwrap_or(u8::MAX);
        let index = self.push(Span { marker, start, duration: 0, depth, kind });
        self.open.push(Open { index, category });
    }

    fn close(&mut self, end: u64) {
        let Some(open) = self.open.pop() else {
            return;
        };
        if let Some(span) = open.index.and_then(|index| self.spans.get_mut(index)) {
            span.duration = nanos_u32(end.saturating_sub(span.start));
        }
        if self.role == Role::Worker && self.open.is_empty() {
            self.send_worker_spans();
        }
    }

    fn push(&mut self, span: Span) -> Option<usize> {
        if self.spans.len() < MAX_SPANS {
            self.spans.push(span);
            Some(self.spans.len() - 1)
        } else {
            self.dropped = self.dropped.saturating_add(1);
            None
        }
    }

    fn wait(&mut self, marker: &'static Marker, start: u64, end: u64) {
        debug_assert!(self.open.is_empty(), "span! is only allowed outside every scope");
        let start = start.max(self.frame_end);
        let duration = nanos_u32(end.saturating_sub(start));
        self.push(Span { marker, start, duration, depth: 0, kind: SpanKind::Wait });
    }

    fn end_frame(&mut self, end: u64) -> CpuFrame {
        debug_assert!(self.open.is_empty(), "end_frame is only allowed outside every scope");
        debug_assert!(self.role == Role::Frame, "end_frame needs frame_thread first");
        let spans = self.spans.as_slice().into();
        self.spans.clear();
        self.frame_end = end;
        CpuFrame { spans, dropped: mem::take(&mut self.dropped) }
    }

    fn send_worker_spans(&mut self) {
        let lost = match self.take_worker_spans() {
            (Some(message), dropped) => {
                let count = message.spans.len() as u64;
                let sent = WORKERS.get().is_some_and(|sender| sender.try_send(message).is_ok());
                if sent { dropped } else { dropped + count }
            }
            (None, dropped) => dropped,
        };
        DROPPED_WORKER_SPANS.fetch_add(lost, Ordering::Relaxed);
    }

    fn take_worker_spans(&mut self) -> (Option<WorkerSpans>, u64) {
        let dropped = u64::from(mem::take(&mut self.dropped));
        if self.spans.is_empty() {
            return (None, dropped);
        }
        let thread = self
            .name
            .get_or_insert_with(|| Arc::from(thread::current().name().unwrap_or("Worker")))
            .clone();
        let spans = self.spans.as_slice().into();
        self.spans.clear();
        (Some(WorkerSpans { thread, spans }), dropped)
    }
}

pub fn frame_thread() {
    THREAD.with_borrow_mut(|thread| {
        thread.role = Role::Frame;
        thread.frame_end = now();
    });
}

pub fn end_frame() -> CpuFrame {
    let end = now();
    THREAD.with_borrow_mut(|thread| thread.end_frame(end))
}

#[doc(hidden)]
pub fn record_wait(marker: &'static Marker, start: Instant, end: Instant) {
    let (start, end) = (nanos(start), nanos(end));
    THREAD.with_borrow_mut(|thread| thread.wait(marker, start, end));
}

#[must_use]
pub fn nanos(instant: Instant) -> u64 {
    let since = instant.saturating_duration_since(epoch());
    u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
}

pub fn dropped_worker_spans() -> u64 {
    DROPPED_WORKER_SPANS.load(Ordering::Relaxed)
}

pub(crate) fn connect_workers(sender: SyncSender<WorkerSpans>) -> bool {
    WORKERS.set(sender).is_ok()
}

fn epoch() -> Instant {
    *EPOCH.get_or_init(Instant::now)
}

#[inline]
fn now() -> u64 {
    nanos(Instant::now())
}

fn nanos_u32(nanos: u64) -> u32 {
    u32::try_from(nanos).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use std::{hint, panic};

    use super::*;
    use crate as profiler;

    fn summary(frame: &CpuFrame) -> Vec<(&'static str, u8, SpanKind)> {
        frame.spans().iter().map(|span| (span.name(), span.depth, span.kind)).collect()
    }

    fn on_frame_thread<T: Send>(test: impl FnOnce() -> T + Send) -> T {
        thread::scope(|scope| {
            scope
                .spawn(|| {
                    frame_thread();
                    test()
                })
                .join()
                .unwrap()
        })
    }

    #[test]
    fn scopes_nest_by_stack_with_parents_first() {
        let frame = on_frame_thread(|| {
            {
                profiler::scope!("RenderLoop", rendering);
                {
                    profiler::scope!("Renderer.Record");
                }
                profiler::wait!("Surface.Acquire");
                profiler::scope!("Overlay.Draw", ui);
            }
            end_frame()
        });
        assert_eq!(
            summary(&frame),
            [
                ("RenderLoop", 0, SpanKind::Work(Category::Rendering)),
                ("Renderer.Record", 1, SpanKind::Work(Category::Rendering)),
                ("Surface.Acquire", 1, SpanKind::Wait),
                ("Overlay.Draw", 2, SpanKind::Work(Category::Ui)),
            ]
        );
    }

    #[test]
    fn early_return_and_panic_close_scopes() {
        fn early() -> Result<(), ()> {
            profiler::scope!("Outer");
            profiler::wait!("Inner");
            Err(())
        }

        let frame = on_frame_thread(|| {
            assert_eq!(early(), Err(()));
            let caught = panic::catch_unwind(|| {
                profiler::scope!("Panics");
                panic!("scope test");
            });
            assert!(caught.is_err());
            end_frame()
        });
        assert_eq!(
            summary(&frame),
            [
                ("Outer", 0, SpanKind::Work(Category::Others)),
                ("Inner", 1, SpanKind::Wait),
                ("Panics", 0, SpanKind::Work(Category::Others)),
            ]
        );
    }

    #[test]
    fn full_buffer_drops_scopes_with_their_children() {
        let frame = on_frame_thread(|| {
            for _ in 0..MAX_SPANS - 1 {
                profiler::scope!("Filler");
            }
            {
                profiler::scope!("Parent");
                profiler::scope!("Child");
            }
            {
                profiler::scope!("Late");
            }
            end_frame()
        });
        let last: Vec<_> = frame.spans().iter().skip(MAX_SPANS - 1).map(Span::name).collect();
        assert_eq!((last, frame.dropped()), (vec!["Parent"], 2));
    }

    #[test]
    fn end_frame_returns_spans_since_the_last_call() {
        let (first, second) = on_frame_thread(|| {
            {
                profiler::scope!("Work");
            }
            let first = end_frame();
            (first, end_frame())
        });
        assert_eq!((first.spans().len(), second.spans().len()), (1, 0));
    }

    #[test]
    fn span_is_clamped_to_the_last_frame_end() {
        let (frame, before) = on_frame_thread(|| {
            let before = Instant::now();
            while Instant::now() == before {
                hint::spin_loop();
            }
            end_frame();
            profiler::span!("WaitForFrameLimit", before, Instant::now());
            (end_frame(), nanos(before))
        });
        assert_eq!(summary(&frame), [("WaitForFrameLimit", 0, SpanKind::Wait)]);
        assert!(frame.spans()[0].start > before);
    }

    #[test]
    fn worker_spans_leave_after_each_top_level_scope() {
        static BUILD: Marker = Marker::Work { name: "ShaderReload.Build", category: None };
        static CHECK: Marker = Marker::Wait { name: "ShaderReload.Check" };
        let mut thread = ThreadSpans::new();
        thread.name = Some(Arc::from("Shader Reload"));
        thread.open(&BUILD, 10);
        thread.open(&CHECK, 11);
        thread.close(12);
        assert_eq!(thread.spans.len(), 2);
        thread.open.pop();
        let (message, dropped) = thread.take_worker_spans();
        let message = message.unwrap();
        assert_eq!((&*message.thread, message.spans.len(), dropped), ("Shader Reload", 2, 0));
        assert!(thread.spans.is_empty());
    }
}
