// Models addressable in pickers: entries without an id (broken/legacy rows)
// are not selectable. The second argument (endpoint API status) is accepted
// for parity with the official selection surface; the open bridge never
// populates it, so no extra filtering happens here.
function selectableModels(models) {
  return (models || []).filter(model => model && model.id);
}

export { selectableModels };
