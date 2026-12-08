# System

Routes focused on meta-information for the Gofer service

| Method | Endpoint |
| ------ | -------- |
| <span class="api-method api-method-get">GET</span> | [`/api/system`](#get-system-parameters) |
| <span class="api-method api-method-patch">PATCH</span> | [`/api/system`](#update-system-parameters) |
| <span class="api-method api-method-get">GET</span> | [`/api/system/metadata`](#describe-current-system-meta-information) |
| <span class="api-method api-method-get">GET</span> | [`/api/system/runs`](#list-the-runs-in-progress-across-all-of-gofer) |
| <span class="api-method api-method-get">GET</span> | [`/api/system/status`](#get-an-overview-of-how-gofer-is-doing) |

---

## Get system parameters

<div class="api-endpoint"><span class="api-method api-method-get">GET</span><code>/api/system</code></div>

**Responses**

| Status | Body | Description |
| ------ | ---- | ----------- |
| `200` | [GetSystemPreferencesResponse](./schemas.md#getsystempreferencesresponse) | successful operation |
| `4XX` | [Error](./schemas.md#error) | Error |
| `5XX` | [Error](./schemas.md#error) | Error |


---

## Update system parameters

<div class="api-endpoint"><span class="api-method api-method-patch">PATCH</span><code>/api/system</code></div>

**Request body** (required): [UpdateSystemPreferencesRequest](./schemas.md#updatesystempreferencesrequest)

**Responses**

| Status | Body | Description |
| ------ | ---- | ----------- |
| `200` | [UpdateSystemPreferencesResponse](./schemas.md#updatesystempreferencesresponse) | successful operation |
| `4XX` | [Error](./schemas.md#error) | Error |
| `5XX` | [Error](./schemas.md#error) | Error |


---

## Describe current system meta-information

<div class="api-endpoint"><span class="api-method api-method-get">GET</span><code>/api/system/metadata</code></div>

Return a number of internal metadata about the Gofer service itself.

**Responses**

| Status | Body | Description |
| ------ | ---- | ----------- |
| `200` | [GetSystemMetadataResponse](./schemas.md#getsystemmetadataresponse) | successful operation |
| `4XX` | [Error](./schemas.md#error) | Error |
| `5XX` | [Error](./schemas.md#error) | Error |


---

## List the runs in progress across all of Gofer

<div class="api-endpoint"><span class="api-method api-method-get">GET</span><code>/api/system/runs</code></div>

Meant for operators, like `gofer service drain` waiting for runs to finish before Gofer is stopped.

**Responses**

| Status | Body | Description |
| ------ | ---- | ----------- |
| `200` | [ListActiveRunsResponse](./schemas.md#listactiverunsresponse) | successful operation |
| `4XX` | [Error](./schemas.md#error) | Error |
| `5XX` | [Error](./schemas.md#error) | Error |


---

## Get an overview of how Gofer is doing

<div class="api-endpoint"><span class="api-method api-method-get">GET</span><code>/api/system/status</code></div>

Meant for operators: version, uptime, runs, extension health, disk use, and settings worth a second look.

**Responses**

| Status | Body | Description |
| ------ | ---- | ----------- |
| `200` | [GetSystemStatusResponse](./schemas.md#getsystemstatusresponse) | successful operation |
| `4XX` | [Error](./schemas.md#error) | Error |
| `5XX` | [Error](./schemas.md#error) | Error |

