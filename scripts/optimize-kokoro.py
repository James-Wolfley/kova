"""Build an optional CPU graph for Kova's pinned Kokoro INT8 model.

Run with uv run --with onnx==1.23.2 scripts/optimize-kokoro.py PATH_TO_KOKORO_DIR.
"""
import argparse
import hashlib
from pathlib import Path

import numpy as np
import onnx
from onnx import helper, numpy_helper

SOURCE = "75635ea3b85a32d00094dcdd61a258aba87c160f7c264c304a7b3ae9d734195e"


def sort_nodes(nodes):
    # The upstream export puts two captured sequences after the Loop that
    # consumes them. Move their producers before the Loop for ONNX validation.
    producers = {value: node for node in nodes for value in node.output}
    seen = set()
    ordered = []

    def visit(node):
        if id(node) in seen:
            return
        seen.add(id(node))
        for name in node.input:
            if name in producers:
                visit(producers[name])
        if node.op_type == "Loop":
            for other in nodes:
                if other.op_type == "SplitToSequence":
                    visit(other)
        ordered.append(node)

    for node in nodes:
        visit(node)
    return ordered


def optimize(model):
    graph = model.graph
    weights = {tensor.name: tensor for tensor in graph.initializer}
    nodes = []

    def constant(values):
        name = f"kova_idx_{len(graph.initializer)}"
        graph.initializer.append(numpy_helper.from_array(np.array(values, dtype=np.int64), name))
        return name

    def op(kind, *inputs, out=None, **attrs):
        out = out or f"kova_node_{len(nodes)}"
        nodes.append(helper.make_node(kind, list(inputs), [out], name=f"kova_{len(nodes)}", **attrs))
        return out

    for node in graph.node:
        if node.op_type != "ConvInteger":
            nodes.append(node)
            continue
        x, weight, x_zero, w_zero = node.input
        attrs = {a.name: list(a.ints) for a in node.attribute}
        dilation, = attrs["dilations"]
        kernel, = attrs["kernel_shape"]
        left, right = attrs["pads"]
        stride, = attrs["strides"]
        # Each column of the matrix is one output filter. Match the time,
        # channel order of the concatenated receptive fields below.
        w = numpy_helper.to_array(weights[weight])
        matrix = w.transpose(2, 1, 0).reshape(-1, w.shape[0]).copy()
        weights[weight].CopyFrom(numpy_helper.from_array(matrix, weight))
        t = op("Transpose", x, perm=[0, 2, 1])
        if kernel > 1:
            t = op("Pad", t, constant([0, left, 0, 0, right, 0]), x_zero)
            windows = []
            for i in range(kernel):
                start = i * dilation
                end = (i + 1 - kernel) * dilation or 2**63 - 1
                windows.append(op("Slice", t, constant([start]), constant([end]),
                                  constant([1]), constant([stride])))
            t = op("Concat", *windows, axis=2)
        t = op("MatMulInteger", t, weight, x_zero, w_zero)
        op("Transpose", t, perm=[0, 2, 1], out=node.output[0])
    del graph.node[:]
    graph.node.extend(sort_nodes(nodes))
    onnx.checker.check_model(model)
    return model.SerializeToString()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    directory = parser.parse_args().directory
    original = (directory / "model.int8.onnx").read_bytes()
    if hashlib.sha256(original).hexdigest() != SOURCE:
        parser.error("Expected Kova's Kokoro INT8 v1.0 model")
    data = optimize(onnx.load_from_string(original))
    if hashlib.sha256(data).hexdigest() != "ff9999ed815eb70964c0ca925cee0dd436d929eb13ab6be72948ebb4d72046b7":
        parser.error("Unexpected optimized graph. Use onnx==1.23.2.")
    output = directory / "model.matmul.onnx"
    with output.open("xb") as f:
        f.write(data)
    print(output, hashlib.sha256(data).hexdigest())
