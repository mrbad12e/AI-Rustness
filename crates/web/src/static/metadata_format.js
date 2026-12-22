// Pure format detection and conversion for API metadata documents.

function isPlainObject(value) {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

export function hasOwn(object, key) {
  return Boolean(object) && Object.prototype.hasOwnProperty.call(object, key);
}

export function detectFormat(doc) {
  if (!isPlainObject(doc)) return "direct";
  const keys = Object.keys(doc);
  if (keys.length === 1 && keys[0] === "providers" && isPlainObject(doc.providers)) {
    return "wrapped";
  }
  return "direct";
}

export function formatLabel(format) {
  return format === "wrapped" ? 'Wrapped under "providers"' : "Direct provider map";
}

// Returns a pure plan; it never changes the input document.
export function planConversion(doc, target) {
  if (!isPlainObject(doc)) {
    return {
      ok: false,
      reason: "invalid",
      message: "The metadata document must be a JSON object.",
    };
  }
  if (target !== "wrapped" && target !== "direct") {
    return { ok: false, reason: "invalid", message: "Choose a target format." };
  }
  const source = detectFormat(doc);
  if (target === source) {
    return {
      ok: false,
      reason: "already",
      message: "The document is already in this format.",
    };
  }
  const warnings = [];
  if (target === "wrapped") {
    if (hasOwn(doc, "providers")) {
      warnings.push(
        'The source has its own "providers" entry. Wrapping keeps it as a nested entry; check the preview.'
      );
    }
    return {
      ok: true,
      source,
      target,
      result: { providers: doc },
      warnings,
      message:
        'The whole document becomes the value of "providers". Unknown keys and fields are preserved.',
    };
  }
  const result = doc.providers;
  if (hasOwn(result, "providers")) {
    warnings.push(
      'The resulting map has an entry named "providers". Check that this is a provider name, not another wrapper.'
    );
  }
  if (hasOwn(result, "models") && isPlainObject(result.models)) {
    warnings.push(
      'The result has a top-level "models" entry. If "providers" was an actual provider name, cancel and edit in Advanced JSON.'
    );
  }
  return {
    ok: true,
    source,
    target,
    result,
    warnings,
    message:
      'The value of "providers" becomes the root object. Unknown fields are preserved; review the preview before applying.',
  };
}
