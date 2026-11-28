use gofer_sdk::config::{Pipeline, Task, global_secret, pipeline_secret};
use std::collections::HashMap;

fn main() {
    let mut pipeline = Pipeline::new("secrets", "Secrets Pipeline").description(concat!(
        "This pipeline shows how to pass pipeline and global secrets to a task. Gofer swaps in the real ",
        "values when the task starts, so they never show up in the pipeline config."
    ));

    // Runs Gofer's debug log program, built from its source in the repo.
    pipeline.task(
        Task::new("simple-task", "golang:1")
            .description("This task has no dependencies so it will run immediately")
            .copy("../../../containers/debug/log", "/src")
            .run("cd /src && go build -o /app/log .")
            .keep(["/app/log"], "debian:13-slim")
            .command(vec!["/app/log".into()])
            .variables(HashMap::from([
                ("SOME_VARIABLE", "something here".to_string()),
                (
                    "ALTERNATE_LOGS_HEADER",
                    pipeline_secret("alternate_logs_header"),
                ),
                (
                    "SOME_GLOBAL_SECRET_I_NEED",
                    global_secret("test_secret_global"),
                ),
            ])),
    );

    pipeline.finish().unwrap();
}
