//! Browser sessions: the pieces of `docs/BROWSER-DESIGN.md` §18 that hold no
//! I/O of their own. The helper area, the browser program and the session
//! table build on them.

pub mod browser;
pub mod chrome;
pub mod netrules;
