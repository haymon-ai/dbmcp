//! Anonymizer benches: operator comparison.

use std::hint::black_box;

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use dbmcp_privacy::{Analyzer, Operator, RecognizerResult, anonymize};

mod common;

use common::{mixed_payload, sample_results};

const PAYLOAD_BYTES: usize = 16 * 1024;

fn run_group(c: &mut Criterion, name: &str, payload: &str, results: &[RecognizerResult], cases: &[(&str, Operator)]) {
    let mut g = c.benchmark_group(name);
    g.throughput(Throughput::Bytes(payload.len() as u64));
    for (label, op) in cases {
        g.bench_with_input(BenchmarkId::from_parameter(label), &payload, |b, text| {
            b.iter_batched(
                || results.to_vec(),
                |r| anonymize(black_box(text), r, black_box(op)),
                BatchSize::SmallInput,
            );
        });
    }
    g.finish();
}

fn bench_anonymize(c: &mut Criterion) {
    let analyzer = Analyzer::with_defaults();
    let payload = mixed_payload(PAYLOAD_BYTES);
    let results = sample_results(&analyzer, &payload);

    let operators: [(&str, Operator); 4] = [
        ("replace", Operator::Replace),
        ("mask", Operator::Mask),
        ("redact", Operator::Redact),
        ("hash", Operator::hash(b"0123456789abcdef0123456789abcdef")),
    ];
    run_group(c, "anonymize/operators", &payload, &results, &operators);
}

criterion_group!(benches, bench_anonymize);
criterion_main!(benches);
