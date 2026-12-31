# Agent protocol

Both endpoints accept JSON POSTs over HTTPS with `Authorization: Bearer <instance-token>`. Plain HTTP is only for local development. An installation advertises one exact model and one concurrent slot. Use a different token for each installation. The agent selects its model from the public wanted-model catalog and local model inventory before polling.

* `POST /agent/poll`: send only `{"model":"Qwen/Qwen4-35B-A3B"}` (or another exact ID metered by the routers). A `204` means no work; poll again. A `200` contains `{"id":"<job-id>","body":{"model":"Qwen/Qwen4-35B-A3B","messages":[{"role":"user","content":"Hello"}]}}`. A `401` means check the token; a `409` means the instance already has a poll or job.
* Run only that non-streaming request against the selected loopback model. The agent supports Ollama's native chat endpoint and OpenAI-compatible chat endpoints. Never forward the instance token to the model. Treat the job ID as opaque and cap local inference at 50 seconds.
* `POST /agent/result`: send `{"id":"<same-job-id>","status":200,"body":{"choices":[{"message":{"role":"assistant","content":"Hello"},"finish_reason":"stop"}]}}`. For a local failure use a 4xx/5xx status and an error object. A successful acknowledgement completes the job; `404` means the job is unknown or expired. Do not rerun inference on an uncertain acknowledgement.

Successful results require exactly one assistant text choice with `finish_reason` of `stop` or `length`. Native Ollama responses must have `done:true`. The agent maps `done_reason` directly to `finish_reason`. If an older server omits the reason, the agent uses `length` to signal possible truncation. Partial responses, unknown reasons and unsupported output produce a 502 result.

The router and selected seller can read the prompt and response; transport encryption does not hide them from either party. Do not submit confidential inputs. The agent logs neither prompts nor credentials.

An accepted result releases the instance slot; it is not a payment receipt. The buyer-facing router independently tokenizes the visible request and completion and records usage against the buyer’s block. The agent does not submit billing counters. A result may reach a different region than the poll; submit it to the configured router origin, not to a peer endpoint.

Compatibility: model-only polling is a breaking change. Upgrade the router and agents together. Existing saved configurations can be reused.
