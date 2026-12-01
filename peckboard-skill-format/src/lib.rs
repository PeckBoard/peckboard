//! `SKILL.md` format + proprietary-content guard, shared by PeckBoard and
//! the public skills hub (`peckboard-skills-hub`), so a skill is parsed,
//! validated and screened identically on both ends.
//!
//! - [`format`] — frontmatter parser/serializer, name/semver validation,
//!   marketplace metadata (`category`, `works_with`).
//! - [`guard`] — refuses text that would leak a credential or an internal
//!   detail. Instance secret values are a parameter ([`guard::SecretValues`]);
//!   the hub passes [`guard::NoSecrets`].
//! - [`actions`] — website action kinds, their class (direct / confirm in
//!   PeckBoard) and parameter checks.
//! - [`live`] — frames of the browser (`/web/live`) and server
//!   (`/api/live`) live channels.

pub mod actions;
pub mod format;
pub mod guard;
pub mod live;
mod patterns;
