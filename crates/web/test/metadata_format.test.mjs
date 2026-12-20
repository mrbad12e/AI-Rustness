import test from "node:test";
import assert from "node:assert/strict";
import {
  detectFormat,
  formatLabel,
  planConversion,
} from "../src/static/metadata_format.js";

test("empty root converts to wrapped and back", () => {
  assert.equal(detectFormat({}), "direct");
  const toWrapped = planConversion({}, "wrapped");
  assert.equal(toWrapped.ok, true);
  assert.deepEqual(toWrapped.result, { providers: {} });
  const back = planConversion(toWrapped.result, "direct");
  assert.equal(back.ok, true);
  assert.deepEqual(back.result, {});
});

test("direct and wrapped round trip preserves nested unknown fields", () => {
  const direct = {
    openai: {
      models: {
        "gpt-x": { efforts: ["low", "high"], docs: "https://example.test", extra: { note: true } },
      },
      custom: 1,
    },
  };
  const toWrapped = planConversion(direct, "wrapped");
  assert.equal(toWrapped.ok, true);
  assert.deepEqual(toWrapped.result, { providers: direct });
  const back = planConversion(toWrapped.result, "direct");
  assert.equal(back.ok, true);
  assert.deepEqual(back.result, direct);
  assert.deepEqual(direct, {
    openai: {
      models: {
        "gpt-x": { efforts: ["low", "high"], docs: "https://example.test", extra: { note: true } },
      },
      custom: 1,
    },
  });
});

test("already converted formats are rejected without a preview", () => {
  const wrapped = { providers: { openai: { models: {} } } };
  assert.equal(detectFormat(wrapped), "wrapped");
  const same = planConversion(wrapped, "wrapped");
  assert.equal(same.ok, false);
  assert.equal(same.reason, "already");
  const direct = { openai: { models: {} } };
  assert.equal(detectFormat(direct), "direct");
  const sameDirect = planConversion(direct, "direct");
  assert.equal(sameDirect.ok, false);
  assert.equal(sameDirect.reason, "already");
});

test("providers as an actual provider key with other keys is treated as direct", () => {
  const doc = {
    providers: { models: { "model-a": { efforts: ["high"] } } },
    openai: { models: {} },
  };
  assert.equal(detectFormat(doc), "direct");
  assert.equal(planConversion(doc, "direct").ok, false);
  const wrapped = planConversion(doc, "wrapped");
  assert.equal(wrapped.ok, true);
  assert.ok(wrapped.warnings.length > 0);
  assert.deepEqual(wrapped.result, { providers: doc });
  const back = planConversion(wrapped.result, "direct");
  assert.equal(back.ok, true);
  assert.deepEqual(back.result, doc);
});

test("single-key providers document is treated as wrapped and warns on unwrap", () => {
  const doc = { providers: { models: { "model-a": { efforts: ["high"] } } } };
  assert.equal(detectFormat(doc), "wrapped");
  const plan = planConversion(doc, "direct");
  assert.equal(plan.ok, true);
  assert.deepEqual(plan.result, doc.providers);
  assert.ok(plan.warnings.some((warning) => warning.includes('"models"')));
});

test("unknown root keys are preserved when wrapping", () => {
  const doc = { openai: { models: {} }, version: 1 };
  const plan = planConversion(doc, "wrapped");
  assert.equal(plan.ok, true);
  assert.deepEqual(plan.result, { providers: doc });
  const back = planConversion(plan.result, "direct");
  assert.equal(back.ok, true);
  assert.deepEqual(back.result, doc);
});

test("invalid input and labels", () => {
  assert.equal(planConversion(null, "wrapped").ok, false);
  assert.equal(planConversion({}, "other").ok, false);
  assert.equal(formatLabel("wrapped"), 'Wrapped under "providers"');
  assert.equal(formatLabel("direct"), "Direct provider map");
});
