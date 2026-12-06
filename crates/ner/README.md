# dbmcp-ner

[![Crates.io](https://img.shields.io/crates/v/dbmcp-ner.svg)](https://crates.io/crates/dbmcp-ner)
[![Docs.rs](https://docs.rs/dbmcp-ner/badge.svg)](https://docs.rs/dbmcp-ner)
[![CI](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml/badge.svg)](https://github.com/haymon-ai/dbmcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://github.com/haymon-ai/dbmcp/blob/master/LICENSE)

Named entity recognition over ONNX Runtime, part of [dbmcp](https://dbmcp.haymon.ai).

## What you get

- `Model::load`: reads a Hugging Face model directory (`config.json`, `tokenizer.json`, `model.onnx`)
- `Model::analyze_batch`: tokenizes each text, splits long texts into overlapping windows, runs them in batches, and decodes BIO tags into byte-offset spans
- The caller maps each label core (`PER` in `B-PER`) to its own label type; spans from overlapping windows are left for the caller to merge
- Local inference only, no network calls

See the main crate: **[dbmcp](https://dbmcp.haymon.ai)** · [Website](https://dbmcp.haymon.ai)
