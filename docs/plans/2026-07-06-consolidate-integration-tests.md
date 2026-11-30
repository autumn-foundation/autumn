# Consolidate Integration Tests Implementation Plan

> **For Claude:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task.

**Goal:** Consolidate all integration tests in `autumn` and `autumn-cli` into single integration test binaries, structured under `integration/` subdirectories.

**Architecture:** Move test files into `tests/integration/`, expose them through `integration/mod.rs`, disable autotests, and define a single test target per crate.

**Tech Stack:** Rust / Cargo

---

### Task 1: Update `crates/autumn-web/Cargo.toml`
**Files:**
- Modify: `crates/autumn-web/Cargo.toml`
Add `autotests = false` in `[package]`, and declare `[[test]]` named `integration_tests`.

### Task 2: Restructure `autumn` tests
**Files:**
- Create: `crates/autumn-web/tests/integration/mod.rs`
- Create: `crates/autumn-web/tests/integration_tests.rs`
- Delete: `crates/autumn-web/tests/security_tests.rs`
- Move all test files directly under `crates/autumn-web/tests/` to `crates/autumn-web/tests/integration/`.
- Move `crates/autumn-web/tests/security/` directory to `crates/autumn-web/tests/integration/security/`.

### Task 3: Update `crates/autumn-cli/Cargo.toml`
**Files:**
- Modify: `crates/autumn-cli/Cargo.toml`
Add `autotests = false` in `[package]`, and declare `[[test]]` named `cli_tests`.

### Task 4: Restructure `autumn-cli` tests
**Files:**
- Create: `crates/autumn-cli/tests/integration/mod.rs`
- Create: `crates/autumn-cli/tests/cli_tests.rs`
- Move all test files directly under `crates/autumn-cli/tests/` to `crates/autumn-cli/tests/integration/`.
- Move `crates/autumn-cli/tests/common/mod.rs` to `crates/autumn-cli/tests/integration/common.rs`.
- Update `config.rs`, `experiments.rs`, and `flags.rs` to use `use crate::integration::common;` instead of `mod common;`.
