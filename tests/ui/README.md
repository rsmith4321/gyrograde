# Shared QML component regressions

Run against an installed Qt Quick Test runtime from the repository root:

```sh
QT_QPA_PLATFORM=offscreen QT_QUICK_BACKEND=software QT_QUICK_CONTROLS_STYLE=Basic \
  qmltestrunner -input tests/ui -platform offscreen
```

The tests import the application components directly. The slider test checks that consecutive
slider inputs in one event-loop turn reach the model, numeric resets center the
thumb, scaled controls keep their values consistent, and keyframe display updates
do not write back while user input writes one keyframe. It needs no media,
application settings or foreground window.

The GPU encoding test checks that restoring a project's export choice or a
codec's saved preference does not overwrite the default for new clips. Explicit
mouse, Space, and Enter changes still persist the selected codec's preference.

This is a component regression, not native application, video preview/export,
platform package, or double-click gesture acceptance. The test does not synthesize
double-clicks. Its mock controller checks keyframe calls without running the
application's keyframe implementation.
