//! Unit tests for `decision`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;

struct AlwaysAnswers;

impl DecisionResponder for AlwaysAnswers {
    fn respond(&self, _request: &DecisionRequest<'_>) -> Option<DecisionReply> {
        Some(DecisionReply::One(0))
    }
}

struct AlwaysAnswersText;

impl DecisionResponder for AlwaysAnswersText {
    fn respond(&self, _request: &DecisionRequest<'_>) -> Option<DecisionReply> {
        // A typed answer now travels as a reply instead of being persisted and
        // picked up on the next poll pass.
        Some(DecisionReply::Text("in my own words".to_string()))
    }
}

mod answers;
mod api_tests;
mod multi;
mod store_tests;
mod waiting;
