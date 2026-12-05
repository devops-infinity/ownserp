use sha2::{Digest, Sha256};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::files::{plan_of, state_of, sync_files};
use super::head::{gelu, tensor_floats};
use super::tokens::{
    CLASSIFIER_TOKEN, FIRST_UNUSED_TOKEN, MAX_TOKENS, PADDING_TOKEN, SEPARATOR_TOKEN, byte_symbols,
};
use super::*;
use crate::scratch_dir::ScratchDir;

fn pinned_file(name: &'static str, body: &[u8]) -> ModelFile {
    ModelFile {
        remote_path: name,
        name,
        byte_count: u64::try_from(body.len()).expect("length"),
        sha256: Box::leak(hex::encode(Sha256::digest(body)).into_boxed_str()),
    }
}

fn serialized_tensors(tensor_specs: &[(&str, Vec<usize>, Vec<f32>)]) -> Vec<u8> {
    let payloads: Vec<(String, Vec<usize>, Vec<u8>)> = tensor_specs
        .iter()
        .map(|(name, shape, floats)| {
            let bytes = floats
                .iter()
                .flat_map(|float| float.to_le_bytes())
                .collect();
            ((*name).to_owned(), shape.clone(), bytes)
        })
        .collect();
    let views: Vec<(String, safetensors::tensor::TensorView<'_>)> = payloads
        .iter()
        .map(|(name, shape, bytes)| {
            let view =
                safetensors::tensor::TensorView::new(safetensors::Dtype::F32, shape.clone(), bytes)
                    .expect("view");
            (name.clone(), view)
        })
        .collect();
    safetensors::serialize(views, None).expect("serialize")
}

fn two_wide_head(output_weights: Vec<f32>) -> Result<ScoringHead> {
    ScoringHead::from_tensors(
        &serialized_tensors(&[("linear.weight", vec![2, 2], vec![1.0, 0.0, 0.0, 1.0])]),
        &serialized_tensors(&[
            ("norm.weight", vec![2], vec![1.0, 1.0]),
            ("norm.bias", vec![2], vec![0.0, 0.0]),
        ]),
        &serialized_tensors(&[
            (
                "linear.weight",
                vec![1, output_weights.len()],
                output_weights,
            ),
            ("linear.bias", vec![1], vec![0.5]),
        ]),
    )
}

fn test_client() -> reqwest::Client {
    reqwest::Client::builder()
        .tls_backend_preconfigured(crate::client::tls_client_config().expect("tls"))
        .no_proxy()
        .build()
        .expect("client")
}

#[test]
fn the_error_function_activation_matches_known_values() {
    for (x, expected) in [(0.0_f32, 0.0_f32), (1.0, 0.841_344_7), (-1.0, -0.158_655_3)] {
        assert!((gelu(x) - expected).abs() < 1e-5, "{x}: {}", gelu(x));
    }
}

#[test]
fn the_scoring_head_activates_normalizes_and_weighs_the_first_token() {
    let head = two_wide_head(vec![2.0, 0.0]).expect("head");
    assert_eq!(head.width(), 2);
    let high = head.score(&[1.0, -1.0]);
    assert!((high - 2.5).abs() < 1e-2, "{high}");
    let low = head.score(&[-1.0, 1.0]);
    assert!((low + 1.5).abs() < 1e-2, "{low}");
}

#[test]
fn a_scoring_head_that_does_not_fit_is_refused_with_the_command_that_repairs_it() {
    let wrong_size = two_wide_head(vec![1.0, 1.0, 1.0]).expect_err("size");
    assert!(
        wrong_size
            .to_string()
            .contains("do not agree on their size"),
        "{wrong_size}"
    );
    assert!(
        wrong_size.remedy().contains("ownserp passage-model sync"),
        "{}",
        wrong_size.remedy()
    );
    let missing = tensor_floats(
        &serialized_tensors(&[("other", vec![1], vec![1.0])]),
        "linear.weight",
    )
    .expect_err("missing");
    assert!(
        missing.to_string().contains("lacks linear.weight"),
        "{missing}"
    );
    assert!(tensor_floats(b"not tensors", "linear.weight").is_err());
}

#[test]
fn a_pair_gets_its_special_tokens_and_the_longer_side_is_cut_to_the_token_cap() {
    assert_eq!(
        paired_tokens(vec![7, 8], vec![9]),
        [CLASSIFIER_TOKEN, 7, 8, SEPARATOR_TOKEN, 9, SEPARATOR_TOKEN]
    );
    let long_passage = paired_tokens(vec![1; 10], vec![2; 900]);
    assert_eq!(long_passage.len(), MAX_TOKENS);
    assert_eq!(long_passage.iter().filter(|token| **token == 1).count(), 10);
    let both_long = paired_tokens(vec![1; 600], vec![2; 600]);
    assert_eq!(both_long.len(), MAX_TOKENS);
    let question_count = both_long.iter().filter(|token| **token == 1).count();
    let passage_count = both_long.iter().filter(|token| **token == 2).count();
    assert!(
        question_count.abs_diff(passage_count) <= 1,
        "{question_count} {passage_count}"
    );
    assert_eq!(both_long.first(), Some(&CLASSIFIER_TOKEN));
    assert_eq!(both_long.last(), Some(&SEPARATOR_TOKEN));
}

#[test]
fn a_batch_is_padded_to_its_longest_row_and_the_padding_is_masked() {
    let batch = padded(&[vec![1, 2, 3], vec![4]]);
    assert_eq!((batch.row_count, batch.tokens_per_row), (2, 3));
    let padding = PADDING_TOKEN.cast_signed();
    assert_eq!(batch.token_ids, [1, 2, 3, 4, padding, padding]);
    assert_eq!(batch.attention_mask, [1, 1, 1, 1, 0, 0]);
    let empty = padded(&[]);
    assert_eq!((empty.row_count, empty.tokens_per_row), (0, 0));
}

#[test]
fn bytes_without_a_vocabulary_entry_gain_an_unused_one() {
    let symbols = byte_symbols();
    assert_eq!(symbols.len(), 256);
    assert_eq!(
        symbols
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        256
    );
    let patched = with_unused_byte_entries(r#"{"model":{"vocab":{"a":5}}}"#).expect("patched");
    let document: serde_json::Value = serde_json::from_str(&patched).expect("json");
    let vocabulary = document["model"]["vocab"].as_object().expect("vocabulary");
    assert_eq!(vocabulary["a"], 5);
    assert_eq!(vocabulary.len(), 256);
    assert!(vocabulary["À"].as_u64().expect("id") >= FIRST_UNUSED_TOKEN);
    assert!(with_unused_byte_entries("{}").is_err());
    assert!(with_unused_byte_entries("no").is_err());
}

#[test]
fn no_model_loads_nothing_and_a_broken_one_says_how_to_repair_it() {
    let scratch = ScratchDir::new("passage-load");
    let directory = scratch.join(PASSAGE_MODEL_DIRECTORY);
    assert!(PassageModel::load(&directory).expect("absent").is_none());
    assert_eq!(passage_model_state(&directory), PassageModelState::Absent);
    std::fs::create_dir_all(&directory).expect("directory");
    std::fs::write(directory.join(TOKENIZER_FILE.name), b"{}").expect("write");
    let incomplete = PassageModel::load(&directory).expect_err("incomplete");
    assert!(
        incomplete.to_string().contains("incomplete"),
        "{incomplete}"
    );
    assert_eq!(passage_model_state(&directory), PassageModelState::Partial);
    for file in MODEL_FILES {
        std::fs::File::create(directory.join(file.name))
            .and_then(|created| created.set_len(file.byte_count))
            .expect("sized file");
    }
    assert!(matches!(
        passage_model_state(&directory),
        PassageModelState::Damaged { .. }
    ));
    let damaged = PassageModel::load(&directory).expect_err("zeros");
    assert!(
        damaged
            .to_string()
            .contains("does not match its pinned SHA-256"),
        "{damaged}"
    );
    assert!(
        damaged.remedy().contains("ownserp passage-model sync"),
        "{}",
        damaged.remedy()
    );
}

#[test]
fn every_file_class_gets_one_state_and_only_verified_bytes_read_ready() {
    let first = pinned_file("first", b"weights");
    let second = pinned_file("second", b"tokens");
    let files = [first, second];
    let classes: [(&str, Option<&[u8]>); 4] = [
        ("absent", None),
        ("short", Some(b"x")),
        ("changed", Some(b"tokenz")),
        ("verified", Some(b"tokens")),
    ];
    for has_first in [false, true] {
        for (label, second_body) in classes {
            let scratch = ScratchDir::new(&format!("passage-state-{has_first}-{label}"));
            if has_first {
                std::fs::write(scratch.join(first.name), b"weights").expect("first");
            }
            if let Some(body) = second_body {
                std::fs::write(scratch.join(second.name), body).expect("second");
            }
            let state = state_of(&scratch, &files);
            let case = format!("{has_first} {label}: {state:?}");
            match (has_first, label) {
                (false, "absent") => assert_eq!(state, PassageModelState::Absent, "{case}"),
                (true, "changed") => assert!(
                    matches!(&state, PassageModelState::Damaged { reason } if reason.contains("second")),
                    "{case}"
                ),
                (true, "verified") => assert_eq!(state, PassageModelState::Ready, "{case}"),
                _ => assert_eq!(state, PassageModelState::Partial, "{case}"),
            }
        }
    }
}

#[test]
fn a_dry_run_names_each_file_a_sync_would_download_and_writes_nothing() {
    let scratch = ScratchDir::new("passage-plan");
    let kept = pinned_file("kept", b"weights");
    let changed = pinned_file("changed", b"original");
    let missing = pinned_file("missing", b"x");
    std::fs::write(scratch.join(kept.name), b"weights").expect("kept");
    std::fs::write(scratch.join(changed.name), b"tampered").expect("changed");
    let plan = plan_of(&scratch, &[kept, changed, missing]);
    let needed: Vec<(&str, bool)> = plan
        .iter()
        .map(|report| (report.name, report.needs_download))
        .collect();
    assert_eq!(
        needed,
        [("kept", false), ("changed", true), ("missing", true)]
    );
    assert_eq!(plan.first().map(|report| report.byte_count), Some(7));
    assert!(!scratch.join(missing.name).exists());
    let model_plan = passage_model_plan(&scratch.join(PASSAGE_MODEL_DIRECTORY));
    assert_eq!(model_plan.len(), MODEL_FILES.len());
    assert!(model_plan.iter().all(|report| report.needs_download));
    assert!(!scratch.join(PASSAGE_MODEL_DIRECTORY).exists());
}

#[tokio::test]
async fn a_sync_saves_verified_files_once_and_refuses_a_file_whose_sha256_does_not_match() {
    let server = MockServer::start().await;
    for (name, body) in [
        ("good", "weights"),
        ("changed", "tampered"),
        ("long", "far too long"),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/{name}")))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
    }
    let scratch = ScratchDir::new("passage-sync");
    let directory = scratch.join(PASSAGE_MODEL_DIRECTORY);
    let client = test_client();
    let good = pinned_file("good", b"weights");
    let first = sync_files(&client, &server.uri(), &directory, &[good])
        .await
        .expect("first");
    assert!(first.iter().all(|report| report.needs_download));
    assert_eq!(
        std::fs::read(directory.join("good")).expect("saved"),
        b"weights"
    );
    let second = sync_files(&client, &server.uri(), &directory, &[good])
        .await
        .expect("second");
    assert!(second.iter().all(|report| !report.needs_download));
    for (file, reason) in [
        (
            pinned_file("changed", b"original"),
            "does not match its pinned size and SHA-256",
        ),
        (pinned_file("long", b"short"), "larger than its pinned"),
        (pinned_file("absent", b"x"), "answered HTTP 404"),
    ] {
        let error = sync_files(&client, &server.uri(), &directory, &[file])
            .await
            .expect_err("refused");
        assert!(error.to_string().contains(reason), "{error}");
        assert_eq!(error.code(), "ownserp.upstream_failed", "{error}");
        assert!(
            error.remedy().contains("ownserp passage-model sync"),
            "{}",
            error.remedy()
        );
        assert!(!directory.join(file.name).exists(), "{}", file.name);
    }
    let leftovers: Vec<String> = std::fs::read_dir(&directory)
        .expect("folder")
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    assert_eq!(leftovers, ["good"], "no temporary file is left behind");
}

#[tokio::test]
async fn an_absent_or_broken_model_does_not_run_and_names_the_reason() {
    let unset = judged(
        None,
        Duration::from_secs(30),
        &CancellationToken::new(),
        |_| (),
    )
    .await
    .expect_err("no folder");
    assert_eq!(unset, NOT_INSTALLED);
    let scratch = ScratchDir::new("passage-judged");
    let directory = scratch.join(PASSAGE_MODEL_DIRECTORY);
    let absent = judged(
        Some(&directory),
        Duration::from_secs(30),
        &CancellationToken::new(),
        |_| (),
    )
    .await
    .expect_err("absent");
    assert_eq!(absent, NOT_INSTALLED);
    std::fs::create_dir_all(&directory).expect("directory");
    std::fs::write(directory.join(TOKENIZER_FILE.name), b"{}").expect("write");
    let broken = judged(
        Some(&directory),
        Duration::from_secs(30),
        &CancellationToken::new(),
        |_| (),
    )
    .await
    .expect_err("broken");
    assert!(broken.contains("cannot be used"), "{broken}");
}

#[test]
fn a_judge_stops_for_good_after_a_failure_a_cancel_or_its_budget() {
    let echo = |_: &str, passages: &[String]| Ok(vec![1.0; passages.len()]);
    let passages = vec!["one".to_owned(), "two".to_owned()];
    let working = judge_for_test(echo, CancellationToken::new(), Duration::from_secs(30));
    assert_eq!(working.judge("q", &passages), Some(vec![1.0, 1.0]));
    assert_eq!(failure_for_test(working), None);

    let spent = judge_for_test(echo, CancellationToken::new(), Duration::ZERO);
    assert_eq!(spent.judge("q", &passages), None);
    let reason = failure_for_test(spent).expect("budget");
    assert!(reason.contains("second budget"), "{reason}");

    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let cancelled = judge_for_test(echo, cancellation, Duration::from_secs(30));
    assert_eq!(cancelled.judge("q", &passages), None);
    assert_eq!(
        failure_for_test(cancelled).as_deref(),
        Some("the call was cancelled")
    );

    let calls = std::cell::Cell::new(0);
    let failing = judge_for_test(
        |_: &str, _: &[String]| {
            calls.set(calls.get() + 1);
            Err(unusable("the network failed"))
        },
        CancellationToken::new(),
        Duration::from_secs(30),
    );
    assert_eq!(failing.judge("q", &passages), None);
    assert_eq!(failing.judge("q", &passages), None);
    assert_eq!(calls.get(), 1, "a failed model is not asked again");
    let reason = failure_for_test(failing).expect("failure");
    assert!(reason.contains("the network failed"), "{reason}");

    let short = judge_for_test(
        |_: &str, _: &[String]| Ok(vec![1.0]),
        CancellationToken::new(),
        Duration::from_secs(30),
    );
    assert_eq!(short.judge("q", &passages), None);
    assert!(failure_for_test(short).is_some_and(|reason| reason.contains("score count")));
}

#[test]
#[ignore = "needs the 132 MB passage model; run ownserp passage-model sync first"]
fn the_synced_model_ranks_a_relevant_passage_above_an_unrelated_one() {
    let directory = passage_model_directory().expect("data folder");
    let model = PassageModel::load(&directory)
        .expect("a usable model")
        .expect("the model is installed");
    let session = model.session().expect("session");
    let passages = vec![
        "Transformer attention lets each token weigh every other token when the model builds its representation.".to_owned(),
        "Cookie settings and privacy choices for this site are stored on your device.".to_owned(),
    ];
    let scores = session
        .scores("how does transformer attention work", &passages)
        .expect("scores");
    assert_eq!(scores.len(), 2);
    assert!(scores[0] > scores[1], "{scores:?}");
}
