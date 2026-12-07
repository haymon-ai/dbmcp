#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["onnx==1.23.2"]
# ///
"""Writes the fixture models for the tests in `crates/ner/src/model.rs`.

Run from this directory: `./make.py`. Each case directory gets the three
files `Model::load` reads: `model.onnx`, `config.json`, `tokenizer.json`.
"""

import json
from pathlib import Path

import onnx
from onnx import TensorProto, helper

LABELS = ["O", "B-PER", "I-PER"]

CONFIG = {"id2label": {str(i): label for i, label in enumerate(LABELS)}}

# One-word vocabulary; whitespace split, no special tokens.
TOKENIZER = {
    "version": "1.0",
    "truncation": None,
    "padding": None,
    "added_tokens": [],
    "normalizer": None,
    "pre_tokenizer": {"type": "Whitespace"},
    "post_processor": None,
    "decoder": None,
    "model": {
        "type": "WordLevel",
        "vocab": {"[UNK]": 0, "[PAD]": 1, "alice": 2},
        "unk_token": "[UNK]",
    },
}


def inputs():
    """The two inputs `Model::analyze_batch` feeds, shaped [batch, seq]."""
    return [
        helper.make_tensor_value_info(name, TensorProto.INT64, ["batch", "seq"])
        for name in ("input_ids", "attention_mask")
    ]


def zero_logits(classes):
    """A graph whose output is all-zero logits shaped [batch, seq, classes]."""
    nodes = [
        helper.make_node("Shape", ["input_ids"], ["batch_seq"]),
        helper.make_node(
            "Constant",
            [],
            ["classes"],
            value=helper.make_tensor("classes", TensorProto.INT64, [1], [classes]),
        ),
        helper.make_node("Concat", ["batch_seq", "classes"], ["logits_shape"], axis=0),
        helper.make_node(
            "ConstantOfShape",
            ["logits_shape"],
            ["logits"],
            value=helper.make_tensor("zero", TensorProto.FLOAT, [1], [0.0]),
        ),
    ]
    output = helper.make_tensor_value_info(
        "logits", TensorProto.FLOAT, ["batch", "seq", classes]
    )
    return helper.make_graph(nodes, "zero_logits", inputs(), [output])


def no_outputs():
    """A graph that computes a value but declares no outputs.

    It needs a node: ONNX Runtime refuses to load a graph with no values at all.
    """
    nodes = [helper.make_node("Identity", ["input_ids"], ["unused"])]
    return helper.make_graph(nodes, "no_outputs", inputs(), [])


def write(case, graph):
    model = helper.make_model(
        graph, opset_imports=[helper.make_opsetid("", 17)], ir_version=8
    )
    onnx.checker.check_model(model)
    directory = Path(__file__).parent / case
    directory.mkdir(exist_ok=True)
    onnx.save(model, directory / "model.onnx")
    for name, content in (("config.json", CONFIG), ("tokenizer.json", TOKENIZER)):
        (directory / name).write_text(json.dumps(content, indent=2) + "\n")


write("matching", zero_logits(len(LABELS)))
write("extra_class", zero_logits(len(LABELS) + 1))
write("no_outputs", no_outputs())
