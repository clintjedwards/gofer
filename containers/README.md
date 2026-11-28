# Gofer Containers

The code for Gofer's own extensions and two small debug programs. None of it is published to a registry.

- `extensions/` holds the extensions every build of Gofer carries. `make extension-images` builds their images, which
  get built into the Gofer binary.
- `debug/` holds tiny Go programs that the example pipelines build from source, to show tasks that wait and log.
