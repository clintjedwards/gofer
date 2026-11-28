use gofer_sdk::config::{Pipeline, Task, pipeline_object};
use std::collections::HashMap;

fn main() {
    let mut pipeline = Pipeline::new("objects", "Objects Pipeline").description(
        "This pipeline shows how a task can read values from Gofer's object store, which keeps them across runs.",
    );

    // Runs Gofer's debug log program, built from its source in the repo. It prints LOGS_HEADER first.
    pipeline.task(
        Task::new("simple-task", "golang:1")
            .description("This task has no dependencies so it will run immediately")
            .copy("../../../containers/debug/log", "/src")
            .run("cd /src && go build -o /app/log .")
            .keep(["/app/log"], "debian:13-slim")
            .command(vec!["/app/log".into()])
            .variables(HashMap::from([
                ("SOME_VARIABLE", "something here"),
                ("LOGS_HEADER", &pipeline_object("logs_header")),
                (
                    "ALTERNATE_LOGS_HEADER",
                    "pipeline_object{{alternate_logs_header}}",
                ),
            ])),
    );

    pipeline.finish().unwrap();
}
