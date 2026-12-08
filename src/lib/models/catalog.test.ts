import assert from "node:assert/strict";
import {
  CURATED_ASR,
  BREEZE,
  GIGAAM_V4,
  TURBO,
  errorFor,
  groupModels,
  picksFor,
} from "./catalog";
import { makeGrading } from "./grading";

const breeze = CURATED_ASR.find((m) => m.id === BREEZE)!;
const turbo = CURATED_ASR.find((m) => m.id === TURBO)!;
for (const langs of [["ru"], ["en", "ru"]]) {
  const picks = picksFor(langs, () => true);
  const grading = makeGrading(langs, "cpu", picks);
  assert.equal(picks[0]?.model.id, BREEZE);
  assert.equal(picks[0]?.role, "pick");
  const groups = groupModels(langs, "cpu", CURATED_ASR, picks);
  assert.ok(!groups.partial.some((r) => r.model.id === BREEZE));
  for (const model of [breeze, { ...breeze, id: "breeze-asr" }]) {
    assert.deepEqual(grading.missing(model), []);
    assert.equal(grading.overall(model).label, "A−");
    assert.equal(grading.grade(model, "en").label, "A−");
    assert.equal(grading.grade(model, "ru").label, "A−");
    assert.equal(grading.grade(model, "ru").editorial, true);
  }
  for (const model of [turbo, { ...turbo, id: "turbo" }])
    assert.equal(grading.grade(model, "ru").label, "A−");
}
// GigaAM v4: in the main list for Russian with English, Breeze stays the pick.
const gigaam = CURATED_ASR.find((m) => m.id === GIGAAM_V4);
assert.ok(gigaam, "the fork offers GigaAM v4 in the main list");
const ruEnPicks = picksFor(["ru", "en"], () => true);
assert.deepEqual(
  ruEnPicks.map((p) => p.model.id),
  [BREEZE],
);
assert.ok(
  groupModels(["ru", "en"], "cpu", CURATED_ASR, ruEnPicks).others.some(
    (r) => r.model.id === GIGAAM_V4,
  ),
);
assert.equal(errorFor(breeze, "ru"), undefined);
assert.ok(
  !picksFor(["ru", "fr"], () => true).some((p) => p.model.id === BREEZE),
);
assert.ok(
  !picksFor(["ru"], (m) => m.id !== BREEZE).some((p) => p.model.id === BREEZE),
);
