# Agent protocol (v1)

Both endpoints accept JSON POSTs over HTTPS with `Authorization: Bearer <instance-token>`. Plain HTTP is only for local development. An installation advertises one exact model and one concurrent slot. Use a different token for each installation. The agent selects its model from the public wanted-model catalog and local model inventory before polling.

* `POST /agent/poll`: send `{"model":"local-chat","rate":1500000}`. Rate is integer micro-USDC per hour; 1,500,000 means 1.50 USDC/hour. A `204` means no work; poll again. A `200` contains `{"id":"<job-id>","body":{"model":"local-chat","messages":[{"role":"user","content":"Hello"}]}}`. A `401` means check the token; a `409` means the instance already has a poll or job.
* Run only that non-streaming request against the selected loopback model. The agent supports Ollama's native chat endpoint and OpenAI-compatible chat endpoints. Never forward the instance token to the model. Treat the job ID as opaque and cap local inference at 50 seconds.
* `POST /agent/result`: send `{"id":"<same-job-id>","status":200,"body":{"choices":[{"message":{"role":"assistant","content":"Hello"}}]}}`. For a local failure use a 4xx/5xx status and an error object. A successful acknowledgement completes the job; `404` means the job is unknown or expired. Do not rerun inference on an uncertain acknowledgement.

The router and selected seller can read the prompt and response; transport encryption does not hide them from either party. Do not submit confidential inputs. The agent logs neither prompts nor credentials.

Compatibility: preserve these endpoint names, required fields, units and status meanings for existing installations. Treat new optional fields as additive. Breaking wire changes need a separately negotiated protocol or new endpoints before old ones are removed.
