# Secret variables reach a run's tasks, but their values are never stored or shown.
PUT http://localhost:8080/api/namespaces/default/pipelines/secrets/image-blobs/{{layer}}
gofer-api-version: v0
Authorization: Bearer {{secret}}
file,fixtures/layer;
HTTP 204

PUT http://localhost:8080/api/namespaces/default/pipelines/secrets/image-blobs/{{config}}
gofer-api-version: v0
Authorization: Bearer {{secret}}
file,fixtures/config;
HTTP 204

PUT http://localhost:8080/api/namespaces/default/pipelines/secrets/image-blobs/{{manifest}}
gofer-api-version: v0
Authorization: Bearer {{secret}}
file,fixtures/manifest;
HTTP 204

# The task only succeeds if it got the secret's real value, not the reference the run shows. It checks the value
# reversed, so the value itself never appears anywhere but the request that starts the run.
POST http://localhost:8080/api/namespaces/default/pipelines/secrets/configs
gofer-api-version: v0
Content-Type: application/json
Authorization: Bearer {{secret}}
{
  "config": {
    "id": "secrets",
    "name": "Secrets",
    "parallelism": 0,
    "tasks": [
        {
            "id": "check",
            "build": {"steps": {"base": "alpine:3.22", "steps": [], "keep": null}},
            "image": {"digest": "{{manifest}}", "source_hash": "hurl"},
            "depends_on": {},
            "variables": {"SCRIPT": "test \"$(echo \"$API_KEY\" | rev)\" = 2retnuh"},
            "inject_api_token": false
        }
    ]
  }
}
HTTP 201

POST http://localhost:8080/api/namespaces/default/pipelines/secrets/configs/1
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 201

# A key can't be both a plain variable and a secret one.
POST http://localhost:8080/api/namespaces/default/pipelines/secrets/runs
gofer-api-version: v0
Content-Type: application/json
Authorization: Bearer {{secret}}
{
  "variables": {"API_KEY": "plain"},
  "secret_variables": {"API_KEY": "hunter2"}
}
HTTP 400
[Asserts]
jsonpath "$.message" contains "can't be both"

# Secret variables follow the same rules as plain ones.
POST http://localhost:8080/api/namespaces/default/pipelines/secrets/runs
gofer-api-version: v0
Content-Type: application/json
Authorization: Bearer {{secret}}
{
  "variables": {},
  "secret_variables": {"GOFER_TOKEN": "some-other-token"}
}
HTTP 400
[Asserts]
jsonpath "$.message" contains "can't be overridden"

POST http://localhost:8080/api/namespaces/default/pipelines/secrets/runs
gofer-api-version: v0
Content-Type: application/json
Authorization: Bearer {{secret}}
{
  "variables": {},
  "secret_variables": {"API_KEY": "hunter2"}
}
HTTP 201
[Asserts]
jsonpath "$.run.variables[?(@.key == 'API_KEY')].value" startsWith "run_secret"
body not contains "hunter2"

GET http://localhost:8080/api/namespaces/default/pipelines/secrets/runs/1
gofer-api-version: v0
Authorization: Bearer {{secret}}
[Options]
retry: 60
retry-interval: 1000
HTTP 200
[Asserts]
jsonpath "$.run.state" == "complete"
jsonpath "$.run.status" == "successful"
body not contains "hunter2"

# The task execution's saved variables have the reference too, not the value.
GET http://localhost:8080/api/namespaces/default/pipelines/secrets/runs/1/tasks/check
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 200
[Asserts]
jsonpath "$.task_execution.status" == "successful"
jsonpath "$.task_execution.variables[?(@.key == 'API_KEY')].value" startsWith "run_secret"
body not contains "hunter2"

# Without the secret, the same task fails, which shows the check above really looked at the value.
POST http://localhost:8080/api/namespaces/default/pipelines/secrets/runs
gofer-api-version: v0
Content-Type: application/json
Authorization: Bearer {{secret}}
{
  "variables": {"API_KEY": "wrong"}
}
HTTP 201

GET http://localhost:8080/api/namespaces/default/pipelines/secrets/runs/2
gofer-api-version: v0
Authorization: Bearer {{secret}}
[Options]
retry: 60
retry-interval: 1000
HTTP 200
[Asserts]
jsonpath "$.run.state" == "complete"
jsonpath "$.run.status" == "failed"
