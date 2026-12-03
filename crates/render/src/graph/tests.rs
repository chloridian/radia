use super::*;

const LIMITS: GraphLimits = GraphLimits { max_dimension: 8192 };

fn color(width: u32) -> TextureDesc {
    TextureDesc { width, height: 64, format: wgpu::TextureFormat::Rgba16Float, samples: 1, mips: 1 }
}

fn clear(texture: TextureId) -> ColorTarget {
    ColorTarget { texture, load: ColorLoad::Clear(wgpu::Color::BLACK) }
}

fn write(graph: &mut Graph<'_>, marker: GpuMarker, target: TextureId, reads: &[TextureId]) {
    let desc = RenderPassDesc { marker, color: &[clear(target)], depth: None, reads };
    graph.render(desc, |_, _| {});
}

#[test]
fn invalid_passes_are_rejected() {
    type Build = fn(&mut Graph<'_>, &mut Graph<'_>);
    type Expected = fn(&GraphError) -> bool;
    let cases: [(Build, Expected); 7] = [
        (
            |graph, _| {
                let a = graph.texture("a", color(64));
                let b = graph.texture("b", color(64));
                write(graph, profiler::marker!("pass", others), b, &[a]);
            },
            |error| matches!(error, GraphError::ReadBeforeWrite { texture: "a", .. }),
        ),
        (
            |graph, _| {
                let a = graph.texture("a", color(64));
                graph.render(
                    RenderPassDesc {
                        marker: profiler::marker!("pass", others),
                        color: &[ColorTarget { texture: a, load: ColorLoad::Load }],
                        depth: None,
                        reads: &[],
                    },
                    |_, _| {},
                );
            },
            |error| matches!(error, GraphError::ReadBeforeWrite { .. }),
        ),
        (
            |graph, _| {
                let a = graph.texture("a", color(64));
                write(graph, profiler::marker!("first", others), a, &[]);
                write(graph, profiler::marker!("second", others), a, &[a]);
            },
            |error| matches!(error, GraphError::ReadAndWrite { pass: "second", .. }),
        ),
        (
            |graph, other| {
                let foreign = other.texture("foreign", color(64));
                write(graph, profiler::marker!("pass", others), foreign, &[]);
            },
            |error| matches!(error, GraphError::ForeignTexture { .. }),
        ),
        (
            |graph, _| {
                let a = graph.texture("a", color(64));
                let b = graph.texture("b", color(32));
                graph.render(
                    RenderPassDesc {
                        marker: profiler::marker!("pass", others),
                        color: &[clear(a), clear(b)],
                        depth: None,
                        reads: &[],
                    },
                    |_, _| {},
                );
            },
            |error| matches!(error, GraphError::MismatchedTargets { .. }),
        ),
        (
            |graph, _| {
                let a = graph.texture("a", TextureDesc { samples: 3, ..color(64) });
                write(graph, profiler::marker!("pass", others), a, &[]);
            },
            |error| matches!(error, GraphError::Unsupported { .. }),
        ),
        (
            |graph, _| {
                let a = graph.texture("a", color(64));
                graph.render(
                    RenderPassDesc {
                        marker: profiler::marker!("pass", others),
                        color: &[clear(a), clear(a)],
                        depth: None,
                        reads: &[],
                    },
                    |_, _| {},
                );
            },
            |error| matches!(error, GraphError::DuplicateTarget { .. }),
        ),
    ];
    for (index, (build, expected)) in cases.into_iter().enumerate() {
        let mut graph = Graph::new(LIMITS);
        let mut other = Graph::new(LIMITS);
        build(&mut graph, &mut other);
        let error = graph.plan().expect_err("an invalid graph was accepted");
        assert!(expected(&error), "case {index} returned {error:?}");
    }
}

#[test]
fn graph_limits_are_enforced() {
    let mut graph = Graph::new(LIMITS);
    let target = graph.texture("target", color(64));
    for _ in 0..=MAX_PASSES {
        write(&mut graph, profiler::marker!("pass", others), target, &[]);
    }
    assert_eq!(graph.plan(), Err(GraphError::TooManyPasses));

    let mut graph = Graph::new(LIMITS);
    for _ in 0..=MAX_TEXTURES {
        graph.texture("texture", color(64));
    }
    assert_eq!(graph.plan(), Err(GraphError::TooManyTextures));
}

#[test]
fn overlapping_textures_never_share_slots() {
    let mut graph = Graph::new(LIMITS);
    let output = graph.output("output", color(64));
    let a = graph.texture("a", color(64));
    let b = graph.texture("b", color(64));
    let c = graph.texture("c", color(64));
    let d = graph.texture("d", color(64));
    let unused = graph.texture("unused", color(64));
    write(&mut graph, profiler::marker!("a", others), a, &[]);
    write(&mut graph, profiler::marker!("b", others), b, &[a]);
    write(&mut graph, profiler::marker!("c", others), c, &[b]);
    write(&mut graph, profiler::marker!("d", others), d, &[a, c]);
    write(&mut graph, profiler::marker!("output", others), output, &[d]);
    let plan = graph.plan().unwrap();
    assert_eq!(plan.slot(output), None);
    assert_eq!(plan.slot(unused), None);
    let textures = [a, b, c, d];
    for (i, &first) in textures.iter().enumerate() {
        for &second in &textures[i + 1..] {
            let (start, end) = plan.lifetime(first).unwrap();
            let (other_start, other_end) = plan.lifetime(second).unwrap();
            let overlap = start <= other_end && other_start <= end;
            if overlap {
                assert_ne!(plan.slot(first), plan.slot(second));
            }
        }
    }
    assert!(plan.slots().len() < textures.len(), "no texture memory was reused");
}

#[test]
fn different_descriptions_never_share_slots() {
    let mut graph = Graph::new(LIMITS);
    let a = graph.texture("a", color(64));
    let b =
        graph.texture("b", TextureDesc { format: wgpu::TextureFormat::Rgba8Unorm, ..color(64) });
    let c = graph.texture("c", color(64));
    write(&mut graph, profiler::marker!("a", others), a, &[]);
    write(&mut graph, profiler::marker!("b", others), b, &[a]);
    write(&mut graph, profiler::marker!("c", others), c, &[b]);
    let plan = graph.plan().unwrap();
    assert_ne!(plan.slot(a), plan.slot(b));
    assert_ne!(plan.slot(b), plan.slot(c));
}

#[test]
fn capture_target_validates_graph_textures() {
    let mut graph = Graph::new(LIMITS);
    let output = graph.output("window", color(64));
    let scene = graph.texture("scene", color(64));
    let msaa = graph.texture("msaa", TextureDesc { samples: 4, ..color(64) });
    let mipped = graph.texture("mipped", TextureDesc { mips: 2, ..color(64) });
    let unused = graph.texture("unused", color(64));
    let unsupported = graph.texture(
        "unsupported",
        TextureDesc { format: wgpu::TextureFormat::Rgba8UnormSrgb, ..color(64) },
    );
    write(&mut graph, profiler::marker!("first", others), scene, &[]);
    write(&mut graph, profiler::marker!("msaa", others), msaa, &[]);
    write(&mut graph, profiler::marker!("mipped", others), mipped, &[]);
    write(&mut graph, profiler::marker!("unsupported", others), unsupported, &[]);
    write(&mut graph, profiler::marker!("second", others), scene, &[]);
    write(&mut graph, profiler::marker!("out", others), output, &[scene]);
    let plan = graph.plan().unwrap();

    let info = graph.capture_target(&plan, "scene").unwrap();
    assert_eq!(info.last_write_pass, 4);
    assert_eq!(info.format, CaptureFormat::Rgba16Float);
    assert_eq!(plan.last_write(scene), Some(4));
    assert_eq!(plan.last_write(unused), None);

    assert_eq!(
        graph.capture_target(&plan, "missing"),
        Err(CaptureError::UnknownTexture { name: "missing".to_owned() })
    );
    assert_eq!(
        graph.capture_target(&plan, "window"),
        Err(CaptureError::NotCopyable { name: "window" })
    );
    assert_eq!(
        graph.capture_target(&plan, "msaa"),
        Err(CaptureError::NotCopyable { name: "msaa" })
    );
    assert_eq!(
        graph.capture_target(&plan, "mipped"),
        Err(CaptureError::NotCopyable { name: "mipped" })
    );
    assert_eq!(
        graph.capture_target(&plan, "unused"),
        Err(CaptureError::NotCopyable { name: "unused" })
    );
    assert_eq!(
        graph.capture_target(&plan, "unsupported"),
        Err(CaptureError::UnsupportedFormat {
            name: "unsupported",
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
        })
    );
}
