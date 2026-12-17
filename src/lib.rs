//! chain-brief: what a file touches before you change it, and what a change
//! costs after. Standard library only; git is reached by running `git`.
//!
//! Code is read, never executed. Input may be an untrusted merge request.

pub mod json;
pub mod lang;
pub mod lexer;
pub mod outline;
pub mod shape;
pub mod config;
pub mod git;
pub mod graph;
pub mod scan;
pub mod brief;
pub mod symbol;
pub mod cost;
pub mod face;
pub mod mcp;
pub mod hook;
mod twin_tokens;
pub mod twins;
pub mod function_twins;
