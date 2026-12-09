import assert from "node:assert/strict";
import {
  ASR_BY_REPO,
  ASR_MODELS,
  CURATED_ASR,
  BREEZE,
  GIGAAM_ML2_RUEN,
  GIGAAM_V4,
  TURBO,
  errorFor,
  groupModels,
  picksFor,
  waitFor,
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
// GigaAM Multilingual v2 ru+en (fork-models.json): its own repo, in the main
// list, graded like Breeze for Russian with English; Breeze stays the pick.
const ruen = CURATED_ASR.find((m) => m.id === GIGAAM_ML2_RUEN);
const ml2 = ASR_MODELS.find((m) => m.id === "gigaam-multilingual-v2-e2e-rnnt")!;
assert.ok(ruen, "the fork offers the ru+en Multilingual v2 in the main list");
assert.notEqual(ruen.repository, ml2.repository);
// A package update must not bring an id or repo the fork already uses: the
// maps by id and by repo would silently keep only one of the two models.
assert.equal(new Set(ASR_MODELS.map((m) => m.id)).size, ASR_MODELS.length);
assert.equal(ASR_BY_REPO.size, ASR_MODELS.length);
assert.equal(ASR_BY_REPO.get(ruen.repository)?.id, GIGAAM_ML2_RUEN);
assert.equal(ASR_BY_REPO.get(ml2.repository)?.id, ml2.id);
assert.ok(
  groupModels(["ru", "en"], "cpu", CURATED_ASR, ruEnPicks).others.some(
    (r) => r.model.id === GIGAAM_ML2_RUEN,
  ),
);
for (const langs of [["ru"], ["ru", "en"]]) {
  const grading = makeGrading(
    langs,
    "cpu",
    picksFor(langs, () => true),
  );
  assert.equal(grading.overall(ruen).label, "A−");
  assert.equal(grading.grade(ruen, "ru").editorial, true);
  assert.equal(grading.wait(ruen), grading.wait(ml2));
}
// English: the measured grade of the unchanged row, not an editorial one.
const enGrade = makeGrading(["en"], "cpu", []).grade(ruen, "en");
assert.notEqual(enGrade.editorial, true);
assert.deepEqual(enGrade, makeGrading(["en"], "cpu", []).grade(ml2, "en"));
// Only the Russian row changed: no inherited Russian error, the rest is the base's.
assert.equal(errorFor(ruen, "ru"), undefined);
assert.ok(errorFor(ml2, "ru") != null);
assert.equal(errorFor(ruen, "fr"), errorFor(ml2, "fr"));
assert.ok(waitFor(ruen, "cpu") != null);
assert.equal(waitFor(ruen, "cpu"), waitFor(ml2, "cpu"));
