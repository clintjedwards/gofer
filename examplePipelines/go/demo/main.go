package main

import (
	"log"

	sdk "github.com/clintjedwards/gofer/sdk/go/config"
)

func main() {
	pipeline := sdk.NewPipeline("demo", "Demo Pipeline").
		Description("Builds a small program, checks it two ways at once, then publishes it. It's the pipeline the " +
			"demo video uses. The first run fails on purpose until you add the registry-token secret: " +
			"gofer secret pipeline put demo registry-token")

	// gofer up turns this into an image: compile the program, then keep only the binary on a small base.
	pipeline.Task(sdk.NewTask("build", "golang:1").
		Copy("./hello", "/src").
		Run("cd /src && CGO_ENABLED=0 go build -o /app/hello .").
		Keep([]string{"/app/hello"}, "debian:13-slim").
		Script("cp /app/hello /gofer/run/hello && /gofer/run/hello"))

	// These two run at the same time, reading what build left in the folder every task in a run shares.
	pipeline.Task(sdk.NewTask("test", "alpine:3.22").
		DependsOn("build", sdk.RequiredParentStatusSuccess).
		Script(`/gofer/run/hello | grep -q "hello" && echo "test: output looks right"`))

	pipeline.Task(sdk.NewTask("size-check", "alpine:3.22").
		DependsOn("build", sdk.RequiredParentStatusSuccess).
		Script(`echo "size-check: the binary is $(du -h /gofer/run/hello | cut -f1)"`))

	// The token is a pipeline secret, so it's never written in this config. Gofer fills it in when the task starts.
	pipeline.Task(sdk.NewTask("publish", "alpine:3.22").
		DependsOn("test", sdk.RequiredParentStatusSuccess).
		DependsOn("size-check", sdk.RequiredParentStatusSuccess).
		Variables(map[string]string{"REGISTRY_TOKEN": sdk.PipelineSecret("registry-token")}).
		Script(`echo "publish: uploading hello with a ${#REGISTRY_TOKEN} character token"`))

	// Runs whether publish worked or not, the way a chat message or cleanup would.
	pipeline.Task(sdk.NewTask("notify", "alpine:3.22").
		DependsOn("publish", sdk.RequiredParentStatusAny).
		Script(`echo "notify: run $GOFER_RUN_ID of $GOFER_PIPELINE_ID finished"`))

	if err := pipeline.Finish(); err != nil {
		log.Fatal(err)
	}
}
