// What `JsRuntime::bootstrap` returns shows that it works. With more, that goes
// to the host, together with a function that script can have.
(function (value, name) {
  if (name === undefined) return value;
  globalThis.tell = (node) => tellHost(name, value, node, {});
  return tellHost(name, value, document.body, 1, null);
})
