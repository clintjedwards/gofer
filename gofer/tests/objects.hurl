# Objects belong to a pipeline or a run, so we make a pipeline of our own first. It gets its own id because hurl runs
# test files in parallel.
# Pipelines can only use image blobs they uploaded themselves, so this one uploads the test image first.
PUT http://localhost:8080/api/namespaces/default/pipelines/objects/image-blobs/{{layer}}
gofer-api-version: v0
Authorization: Bearer {{secret}}
file,fixtures/layer;
HTTP 204

PUT http://localhost:8080/api/namespaces/default/pipelines/objects/image-blobs/{{config}}
gofer-api-version: v0
Authorization: Bearer {{secret}}
file,fixtures/config;
HTTP 204

PUT http://localhost:8080/api/namespaces/default/pipelines/objects/image-blobs/{{manifest}}
gofer-api-version: v0
Authorization: Bearer {{secret}}
file,fixtures/manifest;
HTTP 204

POST http://localhost:8080/api/namespaces/default/pipelines/objects/configs
gofer-api-version: v0
Content-Type: application/json
Authorization: Bearer {{secret}}
{
  "config": {
    "id": "objects",
    "name": "Objects",
    "parallelism": 0,
    "tasks": [
        {
            "id": "task-one",
            "build": {"steps": {"base": "alpine:3.22", "steps": [], "keep": null}},
            "image": {"digest": "{{manifest}}", "source_hash": "hurl"},
            "depends_on": {},
            "variables": {"SCRIPT": "echo Hello from Gofer!"},
            "inject_api_token": false
        }
    ]
  }
}
HTTP 201

POST http://localhost:8080/api/namespaces/default/pipelines/objects/configs/1
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 201

## Pipeline objects

# Store a pipeline object.
POST http://localhost:8080/api/namespaces/default/pipelines/objects/objects/greeting
gofer-api-version: v0
Authorization: Bearer {{secret}}
`hello`
HTTP 201
[Asserts]
jsonpath "$.object.key" == "greeting"

# Read it back.
GET http://localhost:8080/api/namespaces/default/pipelines/objects/objects/greeting
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 200
[Asserts]
body == "hello"

# It shows up in the list.
GET http://localhost:8080/api/namespaces/default/pipelines/objects/objects
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 200
[Asserts]
jsonpath "$.objects" count == 1
jsonpath "$.objects[0].key" == "greeting"
jsonpath "$.objects[0].size" == 5

# Writing over an existing object needs 'force'.
POST http://localhost:8080/api/namespaces/default/pipelines/objects/objects/greeting
gofer-api-version: v0
Authorization: Bearer {{secret}}
`goodbye`
HTTP 400

POST http://localhost:8080/api/namespaces/default/pipelines/objects/objects/greeting?force=true
gofer-api-version: v0
Authorization: Bearer {{secret}}
`goodbye`
HTTP 201

GET http://localhost:8080/api/namespaces/default/pipelines/objects/objects/greeting
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 200
[Asserts]
body == "goodbye"

# The test server caps each pipeline at 10 bytes. Replacing "hello" with "goodbye" above only counted the 2 bytes it
# grew by, but a new 4 byte object would take the pipeline to 11, so it's refused.
POST http://localhost:8080/api/namespaces/default/pipelines/objects/objects/second
gofer-api-version: v0
Authorization: Bearer {{secret}}
`abcd`
HTTP 413
[Asserts]
jsonpath "$.message" contains "is using 7 B of its 10 B object limit"

# The refused upload left nothing behind.
GET http://localhost:8080/api/namespaces/default/pipelines/objects/objects
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 200
[Asserts]
jsonpath "$.objects" count == 1
jsonpath "$.objects[0].size" == 7

# Operators can see how much space objects take up.
GET http://localhost:8080/api/system/status
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 200
[Asserts]
jsonpath "$.storage.object_store.used_bytes" >= 7
jsonpath "$.storage.object_store.max_size" == "auto"
jsonpath "$.storage.object_store.limit_bytes" > 0

# Keys are limited to alphanumerics, underscores, dots, and hyphens.
POST http://localhost:8080/api/namespaces/default/pipelines/objects/objects/bad!key
gofer-api-version: v0
Authorization: Bearer {{secret}}
`hello`
HTTP 400
[Asserts]
jsonpath "$.message" contains "is not a valid key"

# Objects can't be stored for a pipeline that doesn't exist.
POST http://localhost:8080/api/namespaces/default/pipelines/not-a-pipeline/objects/greeting
gofer-api-version: v0
Authorization: Bearer {{secret}}
`hello`
HTTP 404

# Objects aren't readable without a token, even in the default namespace.
GET http://localhost:8080/api/namespaces/default/pipelines/objects/objects/greeting
gofer-api-version: v0
HTTP 401

# Delete it, after which it's gone.
DELETE http://localhost:8080/api/namespaces/default/pipelines/objects/objects/greeting
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 204

GET http://localhost:8080/api/namespaces/default/pipelines/objects/objects/greeting
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 404

DELETE http://localhost:8080/api/namespaces/default/pipelines/objects/objects/greeting
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 404

GET http://localhost:8080/api/namespaces/default/pipelines/objects/objects
gofer-api-version: v0
Authorization: Bearer {{secret}}
HTTP 200
[Asserts]
jsonpath "$.objects" count == 0
