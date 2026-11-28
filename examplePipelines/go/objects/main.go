package main

import (
	"log"

	sdk "github.com/clintjedwards/gofer/sdk/go/config"
)

func main() {
	pipeline := sdk.NewPipeline("objects", "Objects Pipeline").
		Description(`This pipeline shows how a task can read values from Gofer's object store, which keeps them across runs.`)

	// Runs Gofer's debug log program, built from its source in the repo. It prints LOGS_HEADER first.
	pipeline.Task(sdk.NewTask("simple-task", "golang:1").
		Description("This task has no dependencies so it will run immediately").
		Copy("../../../containers/debug/log", "/src").
		Run("cd /src && go build -o /app/log .").
		Keep([]string{"/app/log"}, "debian:13-slim").
		Command("/app/log").
		Variables(map[string]string{
			"SOME_VARIABLE":         "something here",
			"LOGS_HEADER":           sdk.PipelineObject("logs_header"),
			"ALTERNATE_LOGS_HEADER": "pipeline_object{{alternate_logs_header}}",
		}))

	if err := pipeline.Finish(); err != nil {
		log.Fatal(err)
	}
}
