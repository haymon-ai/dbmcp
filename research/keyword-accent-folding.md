# Accent folding for context keywords (PR #613, issue #595)

Research date: 2026-12-08. Question: `words::fold` maps only German `ä ö ü ß` to `ae oe ue ss`. Other accents (`numéro`, `número`, `å ø æ ł ř`) and decomposed input (`u` + U+0308) are not folded, so keyword `numéro nas` never matches column `numero_nas`. How do other tools and standards fold accents, and how should dbmcp fold so that German `führerschein`, `fuehrerschein` and `fuhrerschein` all match?

Pinned sources used below:

- dbmcp: branch `fix/german-identifiers-595` @ `b6c0f47`; `crates/privacy/src/words.rs`, `context.rs`, `recognizers/mod.rs`; `Cargo.lock`.
- Presidio `main`: [`b8b8a41`](https://github.com/microsoft/presidio/tree/b8b8a41f943e05f773db78de16f83c4589186c2d) (2026-12-07). Abbreviated `PRESIDIO`.
- spaCy `master`: [`a83cdd3`](https://github.com/explosion/spaCy/tree/a83cdd39f99fc405838029e3311890c24c5cd095).
- scrubadub `master`: [`53772cb`](https://github.com/LeapBeyond/scrubadub/tree/53772cbef417da290d25c95373031f786ab3b5c6).
- CLDR `main`: [`b5cecf6`](https://github.com/unicode-org/cldr/tree/b5cecf6b68dc2564a86914f698465c012aa0bcbb). Abbreviated `CLDR`.
- Lucene `main`: [`eb728fb`](https://github.com/apache/lucene/tree/eb728fb9e92ef58c6becf65c291295ea77da906b). Abbreviated `LUCENE` (path prefix `lucene/analysis/common/src/java/org/apache/lucene/analysis/`).
- PostgreSQL `master`: [`a2d1429`](https://github.com/postgres/postgres/tree/a2d14299f69a6436223a89a5934af71997caea21). Abbreviated `PG`.
- Unicode: [UAX #15 rev. 58 (Unicode 18.0.0)](https://www.unicode.org/reports/tr15/tr15-58.html), [UTS #18 rev. 25](https://www.unicode.org/reports/tr18/).
- Crate behaviour was checked by running each crate at the exact version listed in section 4 (scratch program, not in the repo).

## Summary

- No PII tool checked folds accents in context words. Presidio, spaCy's default `NORM` and scrubadub only lowercase. Google DLP leaves it to the user's hotword regex.
- The Unicode recipe is NFD, then drop combining marks, then NFC. CLDR `Latin-ASCII` does exactly that, but only after a Latin letter or digit, plus a table for letters with no decomposition (`ß→ss`, `æ→ae`, `ø→o`, `ł→l`, `đ→d`, `ı→i`, `œ→oe`).
- CLDR `Latin-ASCII` maps `ü→u`. CLDR also has a German `de-ASCII` transform that maps `ü→ue` (also NFD `u`+U+0308), then runs `Latin-ASCII`.
- Lucene's German analyzer makes all three German spellings equal: `GermanNormalizationFilter` maps `ü→u` and also `ue→u` (`ae→a`, `oe→o`). Its generic `ASCIIFoldingFilter` maps `ü→u` and does not touch combining marks.
- PostgreSQL `unaccent` maps `ü→u`, `ß→ss`, `ł→l`, and deletes standalone combining marks, so NFD input works. Its rules are built from UnicodeData plus CLDR `Latin-ASCII`.
- `unicode-normalization 0.1.26` is already in dbmcp's `Cargo.lock` and binary (via `rmcp` and `stringprep`/`sqlx-postgres`). Adding it to `dbmcp-privacy` adds no new crate. `deunicode`/`any_ascii` transliterate every script (`顧客→"Gu Ke"`), which is wrong for keyword matching.
- Recommendation: fold like CLDR `Latin-ASCII` (so `ü→u`), keep German keywords in both ASCII spellings (`fuehrerschein`, `fuhrerschein`), and count combining marks as word characters. Details at the end.

## 1. Presidio context enhancer

Presidio compares lowercased lemmas. It has no accent normalization.

- User-supplied context words are lowercased: [`lemma_context_aware_enhancer.py` L102-L106](https://github.com/microsoft/presidio/blob/b8b8a41f943e05f773db78de16f83c4589186c2d/presidio-analyzer/presidio_analyzer/context_aware_enhancers/lemma_context_aware_enhancer.py#L102-L106).
- Recognizer context words are compared with `.lower()` only, as substring (default) or whole word: [L205-L226](https://github.com/microsoft/presidio/blob/b8b8a41f943e05f773db78de16f83c4589186c2d/presidio-analyzer/presidio_analyzer/context_aware_enhancers/lemma_context_aware_enhancer.py#L205-L226).
- Surrounding words are spaCy lemmas, lowercased: [L356-L361](https://github.com/microsoft/presidio/blob/b8b8a41f943e05f773db78de16f83c4589186c2d/presidio-analyzer/presidio_analyzer/context_aware_enhancers/lemma_context_aware_enhancer.py#L356-L361); lemmas come from `token.lemma_` ([`spacy_nlp_engine.py` L200](https://github.com/microsoft/presidio/blob/b8b8a41f943e05f773db78de16f83c4589186c2d/presidio-analyzer/presidio_analyzer/nlp_engine/spacy_nlp_engine.py#L200)); stop words and punctuation are dropped and tokens split at `:` ([`nlp_artifacts.py` L54-L69](https://github.com/microsoft/presidio/blob/b8b8a41f943e05f773db78de16f83c4589186c2d/presidio-analyzer/presidio_analyzer/nlp_engine/nlp_artifacts.py#L54-L69)).
- A grep of `presidio-analyzer/presidio_analyzer` at `PRESIDIO` for `unicodedata`, `NFKD`, `unidecode` finds nothing.

So `numéro` vs `numero` would not match in Presidio either. Its substring mode would let `fuehrerschein` match inside `fuehrerscheinnummer`, but never `führerschein`.

## 2. Other tools

- **spaCy**: the default `NORM` lexeme attribute is `lower` = `string.lower()`: [`lex_attrs.py` L144-L145, L192](https://github.com/explosion/spaCy/blob/a83cdd39f99fc405838029e3311890c24c5cd095/spacy/lang/lex_attrs.py#L144-L192). Language data may add a norm exceptions table. No accent stripping in the default.
- **scrubadub**: the Skype detector looks for the word `skype` with `token.lower()`: [`detectors/skype.py` L69](https://github.com/LeapBeyond/scrubadub/blob/53772cbef417da290d25c95373031f786ab3b5c6/scrubadub/detectors/skype.py#L69). A grep of `scrubadub/` for `unicodedata`, `unidecode`, `NFKD` finds nothing.
- **Google Sensitive Data Protection (DLP)**: a hotword is a user regex near a finding; the documented example uses `(?i)` for case. The page says nothing about accents or normalization: [Customizing match likelihood](https://docs.cloud.google.com/sensitive-data-protection/docs/creating-custom-infotypes-likelihood).
- **AWS Comprehend**: **Not verified.** No user-supplied context keyword feature was found for `DetectPiiEntities`, so there is nothing to compare.

## 3. Unicode and CLDR

- UAX #15 defines NFD as canonical decomposition and NFKD as compatibility decomposition. It does not define accent removal; stripping is "decompose, then drop marks": [UAX #15 §1.3, Table 1](https://www.unicode.org/reports/tr15/tr15-58.html).
- CLDR `Latin-ASCII` does NFD, removes `[:Mn:]+` only after a Latin letter or digit, then NFC: [`Latin-ASCII.xml` L23-L25](https://github.com/unicode-org/cldr/blob/b5cecf6b68dc2564a86914f698465c012aa0bcbb/common/transforms/Latin-ASCII.xml#L23-L25). The comment says it avoids NFKD on purpose (superscripts etc.): [L17-L22](https://github.com/unicode-org/cldr/blob/b5cecf6b68dc2564a86914f698465c012aa0bcbb/common/transforms/Latin-ASCII.xml#L17-L22). So `ü→u`, `é→e`, `ř→r`, `å→a`.
- Letters with no canonical decomposition need explicit rules. `Latin-ASCII` has: `ß→ss` [L36](https://github.com/unicode-org/cldr/blob/b5cecf6b68dc2564a86914f698465c012aa0bcbb/common/transforms/Latin-ASCII.xml#L36), `æ→ae` [L37](https://github.com/unicode-org/cldr/blob/b5cecf6b68dc2564a86914f698465c012aa0bcbb/common/transforms/Latin-ASCII.xml#L37), `ø→o` [L39](https://github.com/unicode-org/cldr/blob/b5cecf6b68dc2564a86914f698465c012aa0bcbb/common/transforms/Latin-ASCII.xml#L39), `đ→d` [L42](https://github.com/unicode-org/cldr/blob/b5cecf6b68dc2564a86914f698465c012aa0bcbb/common/transforms/Latin-ASCII.xml#L42), `ı→i` [L45](https://github.com/unicode-org/cldr/blob/b5cecf6b68dc2564a86914f698465c012aa0bcbb/common/transforms/Latin-ASCII.xml#L45), `ł→l` [L52](https://github.com/unicode-org/cldr/blob/b5cecf6b68dc2564a86914f698465c012aa0bcbb/common/transforms/Latin-ASCII.xml#L52), `œ→oe` [L57](https://github.com/unicode-org/cldr/blob/b5cecf6b68dc2564a86914f698465c012aa0bcbb/common/transforms/Latin-ASCII.xml#L57). (Also `þ→th`, `ð→d` in the same block.)
- The Latin-only guard matters. Under NFD, Cyrillic `й` is `и` + U+0306; stripping every mark would turn it into `и`. CLDR only strips after `[:Latin:]` or a digit.
- CLDR `de-ASCII` maps `ä ö ü` (precomposed or base + U+0308) to `ae oe ue`, then calls `Latin-ASCII`: [`de-ASCII.xml` L13-L29](https://github.com/unicode-org/cldr/blob/b5cecf6b68dc2564a86914f698465c012aa0bcbb/common/transforms/de-ASCII.xml#L13-L29). This is today's `words::fold` spelling.
- UTS #18 Annex C defines `\w` as `\p{alpha} \p{gc=Mark} \p{digit} \p{gc=Connector_Punctuation} \p{Join_Control}`: [UTS #18 Annex C](https://www.unicode.org/reports/tr18/#Compatibility_Properties). dbmcp's `is_word_char` is `is_alphanumeric() || '_'`, which leaves out marks. Rust's `is_alphanumeric` is `Alphabetic` or `Nd/Nl/No` ([std `char`](https://doc.rust-lang.org/std/primitive.char.html#method.is_alphanumeric)); U+0308 is neither (checked: `'\u{308}'.is_alphanumeric() == false`). So `words()` and `push_key_words` split `u\u{308}ber` into `u` and `ber`.
- `is_latin` in `words.rs` ends at U+024F, so U+0308 also counts as "another script" and `push_camel_words` would split there even if the outer split did not.

## 4. Rust crates

Output for each input, run at the version shown (`lower` = `str::to_lowercase`; "strip" = NFD then drop `General_Category=Mark`):

| crate @ version | licence | `ü` | `u`+U+0308 | `ß` | `ł` | `ø` | `æ` | `é` | `顧客` |
|---|---|---|---|---|---|---|---|---|---|
| `unicode-normalization` 0.1.26, strip | (MIT OR Apache-2.0) AND Unicode-3.0 | u | u | ß | ł | ø | æ | e | 顧客 |
| `icu_normalizer` 2.4.0 NFD, strip | Unicode-3.0 | u | u | ß | ł | ø | æ | e | 顧客 |
| `deunicode` 1.6.2 | BSD-3-Clause | u | u | ss | l | o | ae | e | `Gu Ke` |
| `any_ascii` 0.3.3 | ISC | u | u | ss | l | o | ae | e | `GuKe` |
| `unidecode` 0.3.0 (last release 2016) | BSD-3-Clause | u | u | ss | l | o | ae | e | **Not verified** |
| `icu_casemap` 2.4.0 `fold_string` | Unicode-3.0 | ü | ü (NFD kept) | ss | ł | ø | æ | é | 顧客 |
| `caseless` 0.2.2 | MIT | ü | ü (NFD kept) | ss | ł | ø | æ | é | 顧客 |

Versions, licences and dates from the crates.io API on 2026-12-08: `unicode-normalization` 0.1.26 (updated 2026-10-16, deps: `tinyvec`), `deunicode` 1.6.2 (2025-04-27, no deps), `any_ascii` 0.3.3 (2025-06-29, no deps), `unidecode` 0.3.0 (2016-12-26), `icu_normalizer`/`icu_casemap` 2.4.0 (2026-10-22, ICU4X data crates), `caseless` 0.2.2 (2024-12-30, deps: `unicode-normalization`).

- Case folding (`icu_casemap`, `caseless`) does not remove accents. It only adds `ß→ss`.
- Stripping alone does not cover `ß ł ø æ œ đ ı`. A small table is needed (CLDR's list above).
- `deunicode`/`any_ascii` cover everything but turn non-Latin keywords into romanised ASCII with spaces (`顧客→"Gu Ke"`, `номер→"nomer"`). That would change CJK/Cyrillic keywords and how `in_row` splits them.
- Already in dbmcp's `Cargo.lock`: `unicode-normalization 0.1.26` (from `rmcp` and `stringprep`←`sqlx-postgres`, so already linked into the binary) and `icu_normalizer 2.4.0` (from `idna`←`url`/`boon`). `dbmcp-ner` pulls `tokenizers`→`unicode-normalization-alignments`, a different crate. `unicode-normalization` exposes `char::is_combining_mark` (`General_Category=Mark`) and its tables are Unicode 18.0.0.

## 5. Prior art for "match both spellings"

- **Lucene `GermanNormalizationFilter`** (follows the Snowball German stemmer): `ß→ss`; `ä ö ü→a o u`; `ae oe→a o`; `ue→u` when not after a vowel or `q`. Doc comment: "It allows for the fact that ä, ö and ü are sometimes written as ae, oe and ue": [`de/GermanNormalizationFilter.java` L25-L39](https://github.com/apache/lucene/blob/eb728fb9e92ef58c6becf65c291295ea77da906b/lucene/analysis/common/src/java/org/apache/lucene/analysis/de/GermanNormalizationFilter.java#L25-L39), FSM [L53-L106](https://github.com/apache/lucene/blob/eb728fb9e92ef58c6becf65c291295ea77da906b/lucene/analysis/common/src/java/org/apache/lucene/analysis/de/GermanNormalizationFilter.java#L53-L106). `GermanAnalyzer` runs it after `LowerCaseFilter`: [`de/GermanAnalyzer.java` L129-L133](https://github.com/apache/lucene/blob/eb728fb9e92ef58c6becf65c291295ea77da906b/lucene/analysis/common/src/java/org/apache/lucene/analysis/de/GermanAnalyzer.java#L129-L133). Result: `führerschein`, `fuehrerschein`, `fuhrerschein` all become `fuhrerschein`. Lucene collapses both sides to the lossy form.
- **Lucene `ASCIIFoldingFilter`**: `ü→u` [L1368-L1401](https://github.com/apache/lucene/blob/eb728fb9e92ef58c6becf65c291295ea77da906b/lucene/analysis/common/src/java/org/apache/lucene/analysis/miscellaneous/ASCIIFoldingFilter.java#L1368-L1401), `ß→ss` [L1251-L1254](https://github.com/apache/lucene/blob/eb728fb9e92ef58c6becf65c291295ea77da906b/lucene/analysis/common/src/java/org/apache/lucene/analysis/miscellaneous/ASCIIFoldingFilter.java#L1251-L1254), `ł→l` [L833-L851](https://github.com/apache/lucene/blob/eb728fb9e92ef58c6becf65c291295ea77da906b/lucene/analysis/common/src/java/org/apache/lucene/analysis/miscellaneous/ASCIIFoldingFilter.java#L833-L851), `æ→ae` [L317-L323](https://github.com/apache/lucene/blob/eb728fb9e92ef58c6becf65c291295ea77da906b/lucene/analysis/common/src/java/org/apache/lucene/analysis/miscellaneous/ASCIIFoldingFilter.java#L317-L323). It is a per-char table over precomposed letters; it has no case for U+0308, so NFD input keeps its marks. `preserveOriginal` emits the original token beside the folded one: [L76-L96](https://github.com/apache/lucene/blob/eb728fb9e92ef58c6becf65c291295ea77da906b/lucene/analysis/common/src/java/org/apache/lucene/analysis/miscellaneous/ASCIIFoldingFilter.java#L76-L96).
- **Elasticsearch** `asciifolding` wraps Lucene's `ASCIIFoldingFilter`; `preserve_original` emits both tokens: [docs](https://www.elastic.co/docs/reference/text-analysis/analysis-asciifolding-tokenfilter). `icu_folding` is UTR #30 folding that also normalizes Unicode; `unicode_set_filter` can exempt letters (Swedish example `[^åäöÅÄÖ]`): [docs](https://www.elastic.co/docs/reference/elasticsearch/plugins/analysis-icu-folding).
- **PostgreSQL `unaccent`**: rules map `ü→u` [L75](https://github.com/postgres/postgres/blob/a2d14299f69a6436223a89a5934af71997caea21/contrib/unaccent/unaccent.rules#L75), `ß→ss` [L46](https://github.com/postgres/postgres/blob/a2d14299f69a6436223a89a5934af71997caea21/contrib/unaccent/unaccent.rules#L46), `ø→o` [L71](https://github.com/postgres/postgres/blob/a2d14299f69a6436223a89a5934af71997caea21/contrib/unaccent/unaccent.rules#L71), `ł→l` [L145](https://github.com/postgres/postgres/blob/a2d14299f69a6436223a89a5934af71997caea21/contrib/unaccent/unaccent.rules#L145), and U+0308 alone to nothing [L439](https://github.com/postgres/postgres/blob/a2d14299f69a6436223a89a5934af71997caea21/contrib/unaccent/unaccent.rules#L439). The generator uses UnicodeData decompositions plus CLDR `Latin-ASCII`: [`generate_unaccent_rules.py` L4-L27](https://github.com/postgres/postgres/blob/a2d14299f69a6436223a89a5934af71997caea21/contrib/unaccent/generate_unaccent_rules.py#L4-L27).
- **MySQL** `utf8mb4_0900_ai_ci` is UCA 9.0.0 based, accent- and case-insensitive. The manual shows `Ü = U` and `ß = ss` for `utf8mb4_unicode_ci`; it does not state the `ß` result for `_0900_ai_ci`: [MySQL 8.4 §12.10.1](https://dev.mysql.com/doc/refman/8.4/en/charset-unicode-sets.html). `ß` under `_0900_ai_ci`: **Not verified.**

Pattern: generic folders (CLDR `Latin-ASCII`, Lucene `ASCIIFoldingFilter`, `unaccent`, MySQL `_ai`) all treat `ü` as `u`. Only German-specific rules produce `ue` (CLDR `de-ASCII`) or merge `ue` into `u` (Lucene German).

## Recommendation for dbmcp

**Folding.** Change `words::fold` to CLDR `Latin-ASCII` semantics, restricted to letters:

1. ASCII fast path: `if word.is_ascii() { return word.to_ascii_lowercase(); }`.
2. Otherwise `to_lowercase()`, then NFD.
3. Drop a combining mark (`unicode_normalization::char::is_combining_mark`) when the previous kept char is Latin (`is_latin`) or a digit. Keep marks after other scripts.
4. Map letters with no decomposition: `ß ẞ→ss`, `æ→ae`, `œ→oe`, `ø→o`, `ł→l`, `đ ð→d`, `þ→th`, `ı→i`.
5. NFC the result, so non-Latin keywords and text compare in one form (`и`+U+0306 → `й`).

So `ü→u` (not `ue`). This is the generic choice; it also covers Turkish, Hungarian, Finnish and Estonian `ü ö ä`, whose ASCII fallback is the bare vowel. Prototype output: `Führerschein→fuhrerschein`, `numéro→numero`, `Łódź→lodz`, `Ørsted→orsted`, `u\u{308}ber→uber`, `İban→iban`, `STRAẞE→strasse`, `й→й`.

**German `ue` and `u` both match.** Store German umlaut keywords twice, in both ASCII spellings: `fuehrerschein` and `fuhrerschein`, `koerperschaftsteuer` and `korperschaftsteuer`, `persoenliche …` and `personliche …`, `kassenaerztliche …` and `kassenarztliche …`, `betriebsstaette…` and `betriebsstatte…`. Text `führerschein` folds to `fuhrerschein` and hits the second; text `fuehrerschein` hits the first. About 10 umlaut keywords exist today, so the lists grow by about 10 entries. Add a unit test over German keyword lists: every keyword with `ae`, `oe` or `ue` has its bare-vowel twin, except a short allowlist of words with a real vowel pair (`steuer`, `neuer`, `maestro`). This keeps the test honest when someone adds a keyword.

Rejected: Lucene's `GermanNormalizationFilter` collapse (`ue→u` in every word, both sides). It needs no twins, but it is applied to every language's words, so stored keywords must be written in collapsed form (`maestro` would have to be stored as `mastro`; English `issue`, `value` become `issu`, `valu`), and `fold` is not idempotent on `aee`, which breaks the `fold(w) == w` assert. Rejected: keep `ü→ue` (CLDR `de-ASCII`) plus generic stripping for the rest; it fails `fuhrerschein` and non-German `ü`, and still needs twins.

**Keywords and the assert.** Keep keyword lists pre-folded and keep `debug_assert_keywords` (`fold(w) == w`). With the new fold, the assert also forces keywords to be accent-free NFC: `numéro nas` becomes `numero nas`, `numéro d'assurance sociale` becomes `numero d'assurance sociale` (`crates/privacy/src/recognizers/can/sin.rs`). These are the only non-ASCII keywords today. `supportive_keyword` will show the folded form, as it does now.

**NFD and word splitting.** Make `is_word_char` follow UTS #18 `\w`: `c.is_alphanumeric() || c == '_' || is_combining_mark(c)`. Use the same predicate for the split in `push_key_words` (today `!c.is_alphanumeric()`). In `push_camel_words`, let a combining mark keep the script of the char before it, so `u\u{308}` is not split as "Latin meets another script". Regex match offsets are not affected; `fold` only feeds keyword comparison.

**Crate.** Add `unicode-normalization = "0.1.26"` as a direct dependency of `dbmcp-privacy` (workspace dependency). It is already in `Cargo.lock` and already linked into the binary through `rmcp` and `sqlx-postgres`, so the build adds no crate and no licence. Justification for the PR: NFD/NFC need the Unicode decomposition tables; a hand table could cover precomposed Latin-1/Extended-A letters but not decomposed input or recomposition. `icu_normalizer` is also in the lockfile but brings the ICU4X data crates into `dbmcp-privacy` and is a heavier API for the same result. Do not use `deunicode`/`any_ascii`: they romanise non-Latin scripts.

**Performance.** `fold` runs for every word of every JSON key and column name on the per-leaf path, and for window words around each match. Rough scratch micro-benchmark (release, 5 words × 1M, not criterion): ASCII words 22 ns → 15 ns per word (fast path skips the `to_lowercase` + char loop); non-ASCII words 51 ns → 197 ns (NFD + NFC). Almost all column names and keys are ASCII, so the common case gets faster. If the non-ASCII path shows up in `cargo bench -p dbmcp-privacy`, skip the final NFC when the folded output is ASCII. Run the existing `analyze` bench before and after.

**Tests to add.** `numero_nas` column hits `numero nas`; `führerschein`, `fuehrerschein`, `fuhrerschein`, `fu\u{308}hrerschein` keys all boost the German driving licence recognizer; `Straße`/`STRASSE`/`strasse` fold equal; `й` and `и\u{306}` fold equal and keep the breve; `words("u\u{308}ber nr")` yields two words.
