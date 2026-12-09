/**
 * Grades, speeds and picks from @handy-computer/models (the same catalog as
 * src-tauri/src/catalog/catalog.json).
 */
import {
  accuracyGrade,
  bestScore,
  catalog,
  languageIdentity,
  modelMatchesLanguage,
  type CatalogModel,
  type MachineTier,
} from "@handy-computer/models";
import type { GradeLetter } from "@/components/shared/GradeChip";
import forkCatalog from "../../../src-tauri/src/catalog/fork-models.json";

export type { CatalogModel, MachineTier };
export type GradedModel = Pick<CatalogModel, "id" | "languages" | "family">;

const M = catalog.methodology;
export const BREEZE = "Breeze-ASR-25";
export const TURBO = "whisper-large-v3-turbo";
export const GIGAAM_V4 = "gigaam-v4-e2e-rnnt";
export const GIGAAM_ML2_RUEN = "gigaam-multilingual-v2-ruen-e2e-rnnt";

/**
 * The fork's own models (src-tauri/src/catalog/fork-models.json, also loaded
 * by the app): modified copies of a package model, published from the fork's
 * HF repos. Benchmark results are the base model's, except the languages the
 * change affects.
 */
type ForkModel = CatalogModel & {
  basedOn: string;
  changedLanguages: string[];
};
const FORK_MODELS = forkCatalog.models as unknown as ForkModel[];
const FORK_BY_ID = new Map(FORK_MODELS.map((m) => [m.id, m]));

/** The package model whose benchmark results apply to this one. */
const resultsId = (id: string) => FORK_BY_ID.get(id)?.basedOn ?? id;

// Keep upstream benchmark results intact. The fork also supports Russian
// dictation with Breeze, including mixed Russian and English speech.
export const ASR_MODELS = [
  ...catalog.models
    .filter((m) => m.role === "asr")
    .map((m) =>
      m.id === BREEZE && !m.languages.includes("ru")
        ? { ...m, languages: [...m.languages, "ru"] }
        : m,
    ),
  ...FORK_MODELS,
];
export const ASR_BY_REPO = new Map(ASR_MODELS.map((m) => [m.repository, m]));

// The package doesn't curate GigaAM v4 yet; the fork offers it in the main
// list for Russian with English (Egor's dictation check, 08.12.2026). The
// ru+en Multilingual v2 matched Breeze on Egor's asr_eval corpus (09.12.2026).
const FORK_CURATED = new Set([GIGAAM_V4, GIGAAM_ML2_RUEN]);

/** Curated by the package, or by the fork on top of it. */
export const isCurated = (m: Pick<CatalogModel, "id" | "curated">) =>
  m.curated || FORK_CURATED.has(m.id);

/** Curated speech models. */
export const CURATED_ASR = ASR_MODELS.filter(isCurated);

/** Measured word (or character) error for one language, in percent. */
export const errorFor = (
  model: GradedModel,
  language: string,
): number | undefined => {
  const lang = languageIdentity(language);
  if (FORK_BY_ID.get(model.id)?.changedLanguages.includes(lang))
    return undefined;
  return catalog.data.results[resultsId(model.id)]?.accuracy[lang]?.error;
};

export interface Grade {
  letter: GradeLetter;
  /** "A+", "B−"; "—" when the model doesn't speak it, "?" when unmeasured. */
  label: string;
  unsupported?: boolean;
  editorial?: boolean;
}

/**
 * Max error % per grade (F beyond D). Keep in sync with the package's
 * ACCURACY_CEILINGS, which it doesn't export.
 */
export const GRADE_CEILINGS = { A: 5, B: 10, C: 20, D: 30 } as const;

// The package writes the minus as a hyphen; the design sets a real minus.
const minus = (label: string) => label.replace("-", "−");

export const gradeFor = (model: GradedModel, language: string): Grade => {
  if (!modelMatchesLanguage(model, language))
    return { letter: "none", label: "—", unsupported: true };
  const lang = languageIdentity(language);
  if (
    ((model.id === BREEZE || model.id === "breeze-asr") &&
      (lang === "ru" || lang === "en")) ||
    // ru+en Multilingual v2: Russian on par with Breeze on Egor's corpus;
    // English keeps the base model's measured grade (its row is unchanged).
    ((model.id === TURBO ||
      model.id === "turbo" ||
      model.id === GIGAAM_ML2_RUEN) &&
      lang === "ru")
  )
    return { letter: "A", label: "A−", editorial: true };
  const error = errorFor(model, language);
  return error == null ? { letter: "none", label: "?" } : gradeForError(error);
};

/** The grade for an error in percent (an average over several languages). */
export const gradeForError = (error: number): Grade => {
  const grade = accuracyGrade(error);
  return { letter: grade.letter, label: minus(grade.label) };
};

/** Seconds after a 30-second dictation, on this machine's tier. */
export const waitFor = (
  model: Pick<CatalogModel, "id">,
  tier: MachineTier,
): number | undefined => {
  const measured = catalog.getModel(resultsId(model.id));
  return measured && catalog.modelWaitSeconds(measured, tier);
};

/** Several languages: the geometric mean of their errors. */
export const geoMean = (xs: number[]) =>
  Math.exp(xs.reduce((a, x) => a + Math.log(x), 0) / xs.length);

/** No curated model hears this language well (under 20% errors). */
export const isWeakLanguage = (language: string): boolean => {
  const errors = CURATED_ASR.filter((m) => modelMatchesLanguage(m, language))
    .map((m) => errorFor(m, language))
    .filter((e): e is number => e != null);
  return !errors.length || Math.min(...errors) >= M.maxLanguageErrorPercent;
};

/* ---------------- the picks ---------------- */

/** Recommended, Faster, More accurate: always in this order. */
export type PickRole = "pick" | "faster" | "accurate";
const ROLE_ORDER: PickRole[] = ["pick", "faster", "accurate"];

interface ModelPick {
  model: CatalogModel;
  role: PickRole;
}

// A model the package gives several roles shows the strongest: Recommended,
// then Faster (true against Recommended), then More accurate.
const PACKAGE_ROLES = [
  ["best", "pick"],
  ["fast", "faster"],
  ["accurate", "accurate"],
] as const;

/** The package's picks for these languages, one per model, limited to `offered`. */
export const picksFor = (
  languages: string[],
  offered: (model: CatalogModel) => boolean,
): ModelPick[] => {
  // The fork's dictation assessment has no measured error rate to compare
  // against other models, so don't advertise a "more accurate" alternative.
  const langs = languages.map(languageIdentity);
  if (langs.includes("ru") && langs.every((l) => l === "ru" || l === "en")) {
    const breeze = CURATED_ASR.find((m) => m.id === BREEZE);
    if (breeze && offered(breeze)) return [{ model: breeze, role: "pick" }];
  }
  return catalog
    .recommend(languages)
    .filter((r) => offered(r.model))
    .map((r) => {
      const role = PACKAGE_ROLES.find(([p]) => r.roles.includes(p))?.[1];
      return role ? { model: r.model, role } : null;
    })
    .filter((p): p is ModelPick => p !== null)
    .sort((a, b) => ROLE_ORDER.indexOf(a.role) - ROLE_ORDER.indexOf(b.role));
};

/** Usable models for these languages, ordered by the package's overall cost on this tier. */
const rankFor = (
  languages: string[],
  tier: MachineTier,
  models: CatalogModel[],
): Map<string, number> => {
  const scored = models
    .map((model) => {
      if (!languages.every((l) => modelMatchesLanguage(model, l))) return null;
      const errors = languages.map((l) => errorFor(model, l));
      if (errors.some((e) => e == null)) return null;
      const wait = waitFor(model, tier);
      if (wait == null) return null;
      const error = geoMean(errors as number[]);
      const worst = Math.max(...(errors as number[]));
      return {
        model,
        worst,
        cost: bestScore(M, {
          error,
          worstError: worst,
          waitSeconds: wait,
          streaming: model.capabilities.streaming,
        }),
      };
    })
    .filter((s) => s !== null);
  const eligible = scored.filter((s) => s.worst <= M.maxLanguageErrorPercent);
  const pool = (eligible.length ? eligible : scored).sort(
    (a, b) => a.cost - b.cost,
  );
  return new Map(pool.map((s, i) => [s.model.id, i]));
};

/* ---------------- the full list ---------------- */

export interface ModelRow {
  model: CatalogModel;
  /** Its role when it's one of the picks. */
  role: PickRole | null;
  /** Your languages it doesn't speak. */
  missing: string[];
  /** Average error over your languages, when every one is measured. */
  error: number | null;
  wait: number | undefined;
}

interface ModelGroups {
  /** The picks, in order. */
  picks: ModelRow[];
  /** The rest that speak every one of your languages, best value first. */
  others: ModelRow[];
  /** Models missing one of your languages: fewest missing, then accuracy. */
  partial: ModelRow[];
}

export const groupModels = (
  languages: string[],
  tier: MachineTier,
  models: CatalogModel[],
  picks: ModelPick[],
): ModelGroups => {
  const roles = new Map(picks.map((p) => [p.model.id, p.role]));
  const rank = rankFor(languages, tier, models);
  const rows: ModelRow[] = models.map((model) => {
    const errors = languages.map((l) => errorFor(model, l));
    return {
      model,
      role: roles.get(model.id) ?? null,
      missing: languages.filter((l) => !modelMatchesLanguage(model, l)),
      error: errors.every((e) => e != null)
        ? geoMean(errors as number[])
        : null,
      wait: waitFor(model, tier),
    };
  });
  const score = (r: ModelRow) => rank.get(r.model.id) ?? 100 + (r.error ?? 99);
  return {
    picks: picks
      .map((p) => rows.find((r) => r.model.id === p.model.id))
      .filter((r): r is ModelRow => !!r),
    others: rows
      .filter((r) => !r.role && !r.missing.length)
      .sort((a, b) => score(a) - score(b)),
    partial: rows
      .filter((r) => !r.role && r.missing.length)
      .sort(
        (a, b) =>
          a.missing.length - b.missing.length ||
          (a.error ?? 99) - (b.error ?? 99),
      ),
  };
};

/* ---------------- speed on this computer (Try it) ---------------- */

/** Slower than the overall pick's budget; takes under 5 s aren't judged. */
export const isTooSlow = (speechSeconds: number, waitSeconds: number) =>
  speechSeconds >= 5 &&
  speechSeconds / Math.max(waitSeconds, 0.05) <
    M.dictationSeconds / M.overallMaxWaitSeconds;
