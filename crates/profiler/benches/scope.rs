use divan::{Bencher, counter::ItemsCount};

const SCOPES_PER_FRAME: usize = 64;

#[divan::bench]
fn scope_then_end_frame(bencher: Bencher) {
    profiler::frame_thread();
    bencher.counter(ItemsCount::new(SCOPES_PER_FRAME)).bench_local(|| {
        for _ in 0..SCOPES_PER_FRAME {
            profiler::scope!("Bench.Scope");
        }
        profiler::end_frame()
    });
}
