//! Seed catalog copied from `src/provider/mock/mod.rs::mock_model_infos`
//! so the picker is complete even while send is a stub.

pub const PROVIDER_ID: &str = "mock";
pub const DISPLAY_NAME: &str = "Mock";

pub fn seed_models() -> serde_json::Value {
    serde_json::json!([
        {
            "id": "doc-review",
            "display_name": "Mock: document review",
            "capabilities": ["mock", "tools", "interactive"],
            "tier": 3
        },
        {
            "id": "echo",
            "display_name": "Mock: echo",
            "capabilities": ["mock"],
            "tier": 1
        },
        {
            "id": "echo-stream",
            // Not "Mock: echo …": specs pick "Mock: echo" by accessible-name
            // substring, so a shared prefix makes that locator ambiguous.
            "display_name": "Mock: streamed chunks echo",
            "capabilities": ["mock"],
            "tier": 1
        },
        {
            "id": "plan-review",
            "display_name": "Mock: plan review (thinking)",
            "capabilities": ["mock", "reasoning"],
            "tier": 3
        },
        {
            "id": "happy-path",
            "display_name": "Mock: happy path",
            "capabilities": ["mock", "tools"],
            "tier": 3
        },
        {
            "id": "run-command",
            "display_name": "Mock: run command",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "subagent",
            "display_name": "Mock: spawn subagent",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "subagent-native",
            "display_name": "Mock: native (Claude-style) subagent",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "subagent-background",
            "display_name": "Mock: native subagent run in the background",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "subagent-bg-child",
            "display_name": "Mock: subagent child with a background task",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "slow",
            "display_name": "Mock: slow turn (sleep:<secs>)",
            "capabilities": ["mock"],
            "tier": 1
        },
        {
            "id": "lookup",
            "display_name": "Mock: slow web lookup, then a reply",
            "capabilities": ["mock", "tools"],
            "tier": 1
        },
        {
            "id": "mcp",
            "display_name": "Mock: run mcp blocks from the message",
            "capabilities": ["mock", "tools", "reasoning"],
            "tier": 2
        },
        {
            "id": "tool-use",
            "display_name": "Mock: tool use",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "usage",
            "display_name": "Mock: usage",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "crash",
            "display_name": "Mock: crash",
            "capabilities": ["mock"],
            "tier": 1
        },
        {
            "id": "rate-limit",
            "display_name": "Mock: usage limit crash",
            "capabilities": ["mock"],
            "tier": 1
        },
        {
            "id": "tool-orphan-crash",
            "display_name": "Mock: tool start without end then crash",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "tool-error",
            "display_name": "Mock: tool error",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "cli-tools",
            "display_name": "Mock: non-Claude CLI tool names",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "system-blob",
            "display_name": "Mock: system notice without text",
            "capabilities": ["mock"],
            "tier": 1
        },
        {
            "id": "ask",
            "display_name": "Mock: ask",
            "capabilities": ["mock", "interactive"],
            "tier": 2
        },
        {
            "id": "markdown",
            "display_name": "Mock: markdown",
            "capabilities": ["mock", "markdown"],
            "tier": 1
        },
        {
            "id": "ctx",
            "display_name": "Mock: context",
            "capabilities": ["mock"],
            "tier": 1
        },
        {
            "id": "sandbox-probe",
            "display_name": "Mock: agent sandbox probe",
            "capabilities": ["mock", "tools"],
            "tier": 1
        },
        {
            "id": "block",
            "display_name": "Mock: block",
            "capabilities": ["mock", "interactive"],
            "tier": 2
        },
        {
            "id": "todo",
            "display_name": "Mock: to-do list",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "resume-error",
            "display_name": "Mock: rejected conversation resume",
            "capabilities": ["mock"],
            "tier": 1
        },
        {
            "id": "screenshot",
            "display_name": "Mock: tool screenshot",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "diff",
            "display_name": "Mock: file diff",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "thinking",
            "display_name": "Mock: thinking",
            "capabilities": ["mock", "reasoning"],
            "tier": 2
        },
        {
            "id": "auth-error",
            "display_name": "Mock: authentication failure",
            "capabilities": ["mock"],
            "tier": 1
        },
        {
            "id": "auth-error-once",
            "display_name": "Mock: one-time authentication failure",
            "capabilities": ["mock"],
            "tier": 1
        },
        {
            "id": "background",
            "display_name": "Mock: background tasks",
            "capabilities": ["mock", "tools"],
            "tier": 2
        },
        {
            "id": "context-overflow",
            "display_name": "Mock: context overflow",
            "capabilities": ["mock"],
            "tier": 1
        },
        {
            "id": "tasks",
            "display_name": "Mock: task updates",
            "capabilities": ["mock", "tools"],
            "tier": 2
        }
    ])
}
