//! Hooks a plugin may subscribe to and the capability each payload needs.

use crate::Capability;

/// Hook delivering a manifest schedule firing.
pub const SCHEDULE_FIRE: &str = "schedule.fire";

/// Every hook a manifest may subscribe to, with the capabilities its payload
/// exposes. A subscription needs all of them.
pub const HOOKS: &[(&str, &[Capability])] = &[
    ("mcp.tool.invoke", &[]),
    ("http.request.before", &[]),
    ("http.request.authed", &[]),
    ("timer.tick", &[]),
    (SCHEDULE_FIRE, &[]),
    ("session.message.before", &[Capability::SessionsRead]),
    ("session.agent.ended", &[Capability::SessionsRead]),
    ("session.prehatch.answer", &[Capability::SessionsWrite]),
    ("session.prehatch.cancel", &[Capability::SessionsWrite]),
    ("session.user.answer", &[Capability::Questions]),
    ("question.pending", &[Capability::Questions]),
    ("card.step.after", &[Capability::Cards]),
    ("project.paused", &[Capability::Projects]),
    ("worker.blocked", &[Capability::Projects]),
    ("terminal.hosts.list", &[Capability::Ssh]),
    ("terminal.host.resolve", &[Capability::Ssh]),
];

/// Capabilities a hook subscription needs; `None` for an unknown hook.
pub fn hook_capabilities(hook: &str) -> Option<&'static [Capability]> {
    HOOKS.iter().find(|(h, _)| *h == hook).map(|(_, c)| *c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sixteen_hooks() {
        assert_eq!(HOOKS.len(), 16);
        assert_eq!(
            hook_capabilities("card.step.after"),
            Some(&[Capability::Cards][..])
        );
        assert_eq!(hook_capabilities("card.create.before"), None);
    }
}
