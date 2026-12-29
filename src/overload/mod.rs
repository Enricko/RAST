//! Overload protection: one program that takes too much does not take the
//! server and every other program down with it.
//!
//! **The guard** is a small root program in a unit of its own
//! (`rast-overload.service`, [`unit`]): RAST itself may be the one that waits
//! for memory. It looks at the server every few seconds, more often when
//! something runs short, and holds the one program that takes it all:
//!
//! | short | what happens to that program |
//! |---|---|
//! | memory | it gets no more; if it goes on, it is paused where it stands |
//! | disk | it reads and writes at a share of its speed |
//! | processor | the others go first |
//! | processes | it can start no more, and is paused |
//!
//! Everything else goes on as before, and the limits go when the shortage is
//! over. [`engine`] decides, [`kernel`] reads and writes the server,
//! [`guard`] runs both. Nothing in them needs RAST, a database or a runtime.
//!
//! **RAST** ([`service`]) starts the guard through the root helper, follows
//! what it does in `/run/rast-overload/state.json`, tells administrators
//! ([`words`]), and passes on what they choose: end the program, let it go
//! on, never limit it. [`names`] turns cgroup paths into programs that people
//! know. The two only share the files in [`types`].

pub mod engine;
pub mod exempt;
pub mod family;
pub mod guard;
pub mod kernel;
pub mod names;
pub mod service;
pub mod types;
pub mod unit;
pub mod words;
pub mod world;

pub use service::{spawn, Runtime};
