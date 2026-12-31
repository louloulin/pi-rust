# Real-provider end-to-end agent verification

- provider/model: `minimax-cn/MiniMax-M2.7` (invalid-credential fixture: `minimax`)
- pi-rust: `/Users/louloulin/appx/pi/pi-rust/target/debug/pi`
- reference: `/opt/homebrew/bin/pi`

| scenario | check | status | detail |
| --- | --- | --- | --- |
| `a1_text_print` | rust exit 0 | yes | rc=0 |
| `a1_text_print` | ts exit 0 | yes | rc=0 |
| `a1_text_print` | rust stdout contains OK | yes |  |
| `a1_text_print` | ts stdout contains OK | yes |  |
| `a1_text_print` | rust produced no panic | yes |  |
| `a1_text_print` | ts produced no panic | yes |  |
| `a2_json_events` | rust emits the core sequence | yes | missing=[] |
| `a2_json_events` | rust brackets the run with agent_start/agent_end | yes | head=['user_message'] tail=[] |
| `a2_json_events` | ts emits the core sequence | yes | missing=[] |
| `a2_json_events` | ts brackets the run with agent_start/agent_end | yes | head=['session'] tail=['agent_settled'] |
| `a2_json_events` | rust reports usage | yes | {"cache_read": 11643, "cache_write": 0, "input": 123, "output": 16, "total": 11782} |
| `a2_json_events` | ts reports usage | yes | {"input": 0, "output": 16, "cacheRead": 12760, "cacheWrite": 0, "totalTokens": 12776, "cost": {"input": 0, "output": 1.9 |
| `a2_json_events` | rust usage carries prompt/output tokens | yes | {"cache_read": 11643, "cache_write": 0, "input": 123, "output": 16, "total": 11782} |
| `a2_json_events` | rust usage.total equals input+cache_read+output | yes | total=11782 expected=11782 |
| `a2_json_events` | ts usage carries prompt/output tokens | yes | {"input": 0, "output": 16, "cacheRead": 12760, "cacheWrite": 0, "totalTokens": 12776, "cost": {"input": 0, "output": 1.9 |
| `a3_tool_round_trip` | rust exit 0 | yes | rc=0 |
| `a3_tool_round_trip` | rust executed the read tool | yes | [{"name": "read", "id_present": true, "args_present": true}] |
| `a3_tool_round_trip` | rust ran a second turn after the tool result | yes | turn_start x2 |
| `a3_tool_round_trip` | rust no panic | yes |  |
| `a3_tool_round_trip` | ts exit 0 | yes | rc=0 |
| `a3_tool_round_trip` | ts executed the read tool | yes | [{"name": "read", "id_present": true, "args_present": true}] |
| `a3_tool_round_trip` | ts ran a second turn after the tool result | yes | turn_start x2 |
| `a3_tool_round_trip` | ts no panic | yes |  |
| `a4_multi_tool` | rust exit 0 | yes | rc=0 |
| `a4_multi_tool` | rust saw tool executions | yes | [{"name": "bash", "id_present": true, "args_present": true}, {"name": "read", "id_present": true, "args_present": true}] |
| `a4_multi_tool` | ts exit 0 | yes | rc=0 |
| `a4_multi_tool` | ts saw tool executions | yes | [{"name": "bash", "id_present": true, "args_present": true}, {"name": "read", "id_present": true, "args_present": true}] |
| `a5_session` | rust exit 0 | yes | rc=0 |
| `a5_session` | rust persisted a session file | yes | ["sessions/session-18ddf27342337d88.sqlite"] |
| `a5_session` | rust session store holds the transcript | yes | format=.sqlite records=2 |
| `a5_session` | ts exit 0 | yes | rc=0 |
| `a5_session` | ts persisted a session file | yes | ["sessions/2026-10-13T01-26-45-692Z_01a132de-82bc-772c-bb4f-7870711097e6.jsonl"] |
| `a5_session` | ts session store holds the transcript | yes | format=.jsonl records=6 |
| `a5_session` | ts jsonl holds a user and an assistant message | yes | ["None", "assistant", "system", "user"] |
| `a6_rpc` | rust answered with parsable JSON | yes | {"rc": 0, "timed_out": false, "line_count": 1, "first_lines": [{"error": {"code": -32601, "message": "method not found:  |
| `a6_rpc` | ts answered with parsable JSON | yes | {"rc": 0, "timed_out": false, "line_count": 1, "first_lines": [{"id": 1, "type": "response", "success": false, "error":  |
| `unknown_model` | rust did not panic | yes |  |
| `unknown_model` | ts did not panic | yes |  |
| `unknown_model` | both sides exit 0 | yes | rust=0 ts=0 |
| `unknown_model` | both sides warn that the id is a custom model | yes | rust has the warning |
| `unknown_provider` | rust did not panic | yes |  |
| `unknown_provider` | ts did not panic | yes |  |
| `unknown_provider` | both sides exit non-zero | yes | rust=78 ts=1 |
| `unknown_provider` | exit codes match | diverged | rust=78 ts=1 (declared: sysexits vs flat 1) |
| `unknown_provider` | both sides name the provider and point at --list-models | yes | rust= unknown provider `no-such-provider-xyz`; use --list-models to see the available providers |
| `bad_credential` | rust did not panic | yes |  |
| `bad_credential` | ts did not panic | yes |  |
| `bad_credential` | both sides exit non-zero | yes | rust=70 ts=1 |
| `bad_credential` | exit codes match | diverged | rust=70 ts=1 (declared: sysexits vs flat 1) |
| `bad_credential` | both sides surface the upstream 401 | yes | rust=d api key"},"request_id":"071cbbeac0607471a8170805af8fd352"} |
| `a8_with_extensions` | rust exit 0 | yes | rc=0 |
| `a8_with_extensions` | ts exit 0 | yes | rc=0 |
| `a8_with_extensions` | rust produced a reply | yes |  |
| `a9_continue` | rust turn 1 exited 0 | yes | rc=0 |
| `a9_continue` | rust turn 1 persisted a session | yes | ["sessions/session-18ddf27d307865e0.sqlite"] |
| `a9_continue` | rust turn 2 recalls the name from turn 1 | yes | Zx7q |
| `a9_continue` | ts turn 1 exited 0 | yes | rc=0 |
| `a9_continue` | ts turn 1 persisted a session | yes | ["sessions/2026-10-13T01-27-31-193Z_01a132df-3478-7630-90bd-6fdb5601df53.jsonl"] |
| `a9_continue` | ts turn 2 recalls the name from turn 1 | yes | Zx7q |
| `a10_list_models` | rust exited 0 | yes | rc=0 |
| `a10_list_models` | ts exited 0 | yes | rc=0 |
