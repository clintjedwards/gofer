package main

import (
	"log"

	sdk "github.com/clintjedwards/gofer/sdk/go/config"
)

func main() {
	pipeline := sdk.NewPipeline("secrets", "Secrets Pipeline").
		Description(
			"This pipeline shows how to pass pipeline and global secrets to a task. Gofer swaps in the real " +
				"values when the task starts, so they never show up in the pipeline config.")

	// Runs Gofer's debug log program, built from its source in the repo.
	pipeline.Task(sdk.NewTask("simple-task", "golang:1").
		Description("This task has no dependencies so it will run immediately").
		Copy("../../../containers/debug/log", "/src").
		Run("cd /src && go build -o /app/log .").
		Keep([]string{"/app/log"}, "debian:13-slim").
		Command("/app/log").
		Variables(map[string]string{
			"SOME_VARIABLE":             "something here",
			"ALTERNATE_LOGS_HEADER":     sdk.PipelineSecret("alternate_logs_header"),
			"SOME_GLOBAL_SECRET_I_NEED": sdk.GlobalSecret("test_secret_global"),
		}))

	if err := pipeline.Finish(); err != nil {
		log.Fatal(err)
	}
}
