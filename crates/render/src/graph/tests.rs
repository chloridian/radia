use super::*;

const LIMITS: GraphLimits = GraphLimits { max_dimension: 8192, max_array_layers: 256 };

fn color(width: u32) -> TextureDesc {
    TextureDesc {
        width,
        height: 64,
        format: wgpu::TextureFormat::Rgba16Float,
        samples: 1,
        mips: 1,
        layers: 1,
    }
}

fn depth_desc(layers: u32) -> TextureDesc {
    TextureDesc {
        width: 64,
        height: 64,
        format: wgpu::TextureFormat::Depth32Float,
        samples: 1,
        mips: 1,
        layers,
    }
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

#[test]
fn compute_pass_sets_storage_usage_and_lifetimes() {
    let mut graph = Graph::new(LIMITS);
    let computed = graph.texture("computed", color(64));
    let output = graph.output("window", color(64));
    graph.compute(
        ComputePassDesc {
            marker: profiler::marker!("compute", others),
            reads: &[],
            writes: &[computed],
        },
        |_, _| {},
    );
    write(&mut graph, profiler::marker!("out", others), output, &[computed]);
    let plan = graph.plan().unwrap();
    let slot = plan.slot(computed).unwrap();
    assert_eq!(
        plan.slots()[slot].usage,
        wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING
    );
    assert_eq!(plan.lifetime(computed), Some((0, 1)));
    let info = graph.capture_target(&plan, "computed").unwrap();
    assert_eq!(info.last_write_pass, 0);
}

#[test]
fn compute_pass_rejects_invalid_uses() {
    let mut buffer_only = Graph::new(LIMITS);
    buffer_only.compute(
        ComputePassDesc { marker: profiler::marker!("cull", others), reads: &[], writes: &[] },
        |_, _| {},
    );
    assert!(buffer_only.plan().is_ok());

    type Build = fn(&mut Graph<'_>);
    type Expected = fn(&GraphError) -> bool;
    let cases: [(Build, Expected); 6] = [
        (
            |graph| {
                let a = graph.texture("a", color(64));
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("pass", others),
                        reads: &[a],
                        writes: &[],
                    },
                    |_, _| {},
                );
            },
            |error| matches!(error, GraphError::ReadBeforeWrite { texture: "a", .. }),
        ),
        (
            |graph| {
                let a = graph.texture("a", color(64));
                write(graph, profiler::marker!("init", others), a, &[]);
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("pass", others),
                        reads: &[a],
                        writes: &[a],
                    },
                    |_, _| {},
                );
            },
            |error| matches!(error, GraphError::ReadAndWrite { texture: "a", .. }),
        ),
        (
            |graph| {
                let a = graph.texture("a", color(64));
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("pass", others),
                        reads: &[],
                        writes: &[a, a],
                    },
                    |_, _| {},
                );
            },
            |error| matches!(error, GraphError::DuplicateTarget { texture: "a", .. }),
        ),
        (
            |graph| {
                let out = graph.output("out", color(64));
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("pass", others),
                        reads: &[],
                        writes: &[out],
                    },
                    |_, _| {},
                );
            },
            |error| matches!(error, GraphError::WrongUse { texture: "out", .. }),
        ),
        (
            |graph| {
                let depth = graph.texture("depth", depth_desc(1));
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("pass", others),
                        reads: &[],
                        writes: &[depth],
                    },
                    |_, _| {},
                );
            },
            |error| matches!(error, GraphError::WrongUse { texture: "depth", .. }),
        ),
        (
            |graph| {
                let msaa = graph.texture("msaa", TextureDesc { samples: 4, ..color(64) });
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("pass", others),
                        reads: &[],
                        writes: &[msaa],
                    },
                    |_, _| {},
                );
            },
            |error| matches!(error, GraphError::WrongUse { texture: "msaa", .. }),
        ),
    ];
    for (index, (build, expected)) in cases.into_iter().enumerate() {
        let mut graph = Graph::new(LIMITS);
        build(&mut graph);
        let error = graph.plan().expect_err("an invalid compute graph was accepted");
        assert!(expected(&error), "case {index} returned {error:?}");
    }
}

#[test]
fn array_texture_and_mip_chain_validation() {
    let mut valid = Graph::new(LIMITS);
    let shadows = valid.texture("shadows", depth_desc(4));
    let hiz = valid.texture(
        "hiz",
        TextureDesc { format: wgpu::TextureFormat::R32Float, mips: 5, ..color(64) },
    );
    for layer in 0..4 {
        valid.render(
            RenderPassDesc {
                marker: profiler::marker!("shadow", others),
                color: &[],
                depth: Some(DepthTarget { texture: shadows, load: DepthLoad::Clear(1.0), layer }),
                reads: &[],
            },
            |_, _| {},
        );
    }
    valid.compute(
        ComputePassDesc {
            marker: profiler::marker!("hiz", others),
            reads: &[shadows],
            writes: &[hiz],
        },
        |_, _| {},
    );
    assert!(valid.plan().is_ok());

    type Build = fn(&mut Graph<'_>);
    type Expected = fn(&GraphError) -> bool;
    let cases: [(Build, Expected); 4] = [
        (
            |graph| {
                let shadows = graph.texture("shadows", depth_desc(4));
                graph.render(
                    RenderPassDesc {
                        marker: profiler::marker!("shadow", others),
                        color: &[],
                        depth: Some(DepthTarget {
                            texture: shadows,
                            load: DepthLoad::Clear(1.0),
                            layer: 4,
                        }),
                        reads: &[],
                    },
                    |_, _| {},
                );
            },
            |error| matches!(error, GraphError::WrongUse { texture: "shadows", .. }),
        ),
        (
            |graph| {
                let too_many = graph.texture("too_many", depth_desc(LIMITS.max_array_layers + 1));
                graph.render(
                    RenderPassDesc {
                        marker: profiler::marker!("shadow", others),
                        color: &[],
                        depth: Some(DepthTarget {
                            texture: too_many,
                            load: DepthLoad::Clear(1.0),
                            layer: 0,
                        }),
                        reads: &[],
                    },
                    |_, _| {},
                );
            },
            |error| matches!(error, GraphError::Unsupported { texture: "too_many" }),
        ),
        (
            |graph| {
                let mips = graph.texture("mips", TextureDesc { mips: 8, ..color(64) });
                write(graph, profiler::marker!("pass", others), mips, &[]);
            },
            |error| matches!(error, GraphError::Unsupported { texture: "mips" }),
        ),
        (
            |graph| {
                let msaa_array =
                    graph.texture("msaa_array", TextureDesc { samples: 4, layers: 2, ..color(64) });
                write(graph, profiler::marker!("pass", others), msaa_array, &[]);
            },
            |error| matches!(error, GraphError::Unsupported { texture: "msaa_array" }),
        ),
    ];
    for (index, (build, expected)) in cases.into_iter().enumerate() {
        let mut graph = Graph::new(LIMITS);
        build(&mut graph);
        let error = graph.plan().expect_err("an invalid array/mip graph was accepted");
        assert!(expected(&error), "case {index} returned {error:?}");
    }
}
