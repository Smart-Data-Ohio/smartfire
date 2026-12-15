//! Request contracts captured directly from Rails d7c7de92 on its pinned seed.
use crate::controllers::presenters::test_support::{Req, TestApp};
use axum::http::{Method, StatusCode};

mod board_nudge;
mod review_regressions;
