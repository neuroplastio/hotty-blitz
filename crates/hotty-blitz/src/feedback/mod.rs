//! Local feedback (SPEC §9.11): what the host shows of a drag or a gesture
//! itself, from its start until the program answers the round that carried
//! its end. None of it is part of the program's document: no `inspect`,
//! morph or delta sees it.

mod hold;
mod ink;
mod motion;
mod moves;
mod release;
mod show;

pub(crate) use hold::{Centre, Feedback, Part, Sent, Went, What, Wheeled};
pub(crate) use ink::{Ink, Stroke};
pub(crate) use motion::Motion;
pub(crate) use moves::{Coast, RESISTANCE, WheelOp};
pub(crate) use release::{Release, Settled, Zoom};
