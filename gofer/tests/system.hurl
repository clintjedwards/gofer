GET http://localhost:8080/api/system/metadata
gofer-api-version: v0
HTTP 200
[Asserts]
jsonpath "$.accepting_runs" == true

# Other tests start runs alongside this one, so only the shape is checked. Draining isn't tested here since it would
# hold up their runs.
GET http://localhost:8080/api/system/runs
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 200
[Asserts]
jsonpath "$.running" isCollection
jsonpath "$.queued" >= 0

# An update with nothing in it succeeds without changing anything.
PATCH http://localhost:8080/api/system
gofer-api-version: v0
Content-Type: application/json
Authorization: Bearer {{secret}}
{}
HTTP 200

# Other tests run alongside this one, so only what they can't change is checked exactly. The test server runs
# without TLS and with the default secret encryption key, which are both worth a warning.
GET http://localhost:8080/api/system/status
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 200
[Asserts]
jsonpath "$.started" > 0
jsonpath "$.accepting_runs" == true
jsonpath "$.runs.global_limit" == 2000
jsonpath "$.namespaces" >= 1
jsonpath "$.storage.database_bytes" > 0
jsonpath "$.warnings" count == 2
jsonpath "$.warnings[0]" contains "server.use_tls"
jsonpath "$.warnings[1]" contains "secret_store.sqlite.encryption_key"
