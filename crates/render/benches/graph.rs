use divan::Bencher;
use render::{
    ColorLoad, ColorTarget, DepthLoad, DepthTarget, Graph, GraphLimits, RenderPassDesc, TextureDesc,
};

const LIMITS: GraphLimits = GraphLimits { max_dimension: 8192, max_array_layers: 256 };

fn desc(format: wgpu::TextureFormat) -> TextureDesc {
    TextureDesc { width: 1920, height: 1080, format, samples: 1, mips: 1, layers: 1 }
}

#[divan::bench(args = [4, 40, 256])]
fn build_and_plan(bencher: Bencher, passes: usize) {
    bencher.bench(|| {
        let mut graph = Graph::new(LIMITS);
        let depth = graph.texture("depth", desc(wgpu::TextureFormat::Depth32Float));
        let mut previous = graph.texture("scene", desc(wgpu::TextureFormat::Rgba16Float));
        graph.render(
            RenderPassDesc {
                marker: profiler::marker!("first", others),
                color: &[ColorTarget {
                    texture: previous,
                    load: ColorLoad::Clear(wgpu::Color::BLACK),
                }],
                depth: Some(DepthTarget { texture: depth, load: DepthLoad::Clear(0.0), layer: 0 }),
                reads: &[],
            },
            |_, _| {},
        );
        for _ in 1..passes - 1 {
            let next = graph.texture("step", desc(wgpu::TextureFormat::Rgba16Float));
            graph.render(
                RenderPassDesc {
                    marker: profiler::marker!("step", others),
                    color: &[ColorTarget {
                        texture: next,
                        load: ColorLoad::Clear(wgpu::Color::BLACK),
                    }],
                    depth: None,
                    reads: &[previous],
                },
                |_, _| {},
            );
            previous = next;
        }
        let output = graph.output("window", desc(wgpu::TextureFormat::Bgra8Unorm));
        graph.render(
            RenderPassDesc {
                marker: profiler::marker!("copy", others),
                color: &[ColorTarget {
                    texture: output,
                    load: ColorLoad::Clear(wgpu::Color::BLACK),
                }],
                depth: None,
                reads: &[previous],
            },
            |_, _| {},
        );
        graph.plan()
    });
}
