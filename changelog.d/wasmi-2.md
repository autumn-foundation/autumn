### Changed

- [no-plugin] **plugin-sandbox, autumn-edge:** the WebAssembly interpreter is now wasmi
  2.0.6 (was 0.40). It carries the upstream memory-safety and miscompilation
  fixes of the 2.x line. Both hosts compile every function at load, so fuel
  counts stay equal across requests. A module that imports an unknown host
  function is still refused at load; the error now names it as
  `(module,name)` instead of `module::name`.
