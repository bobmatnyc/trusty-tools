## T1. CLI time, ms (installed 0.2.0, extractive summary, no model). Pooled over 19 documents; only runs with 1-min load < 16 at start and end

| series | n | p50 | p95 | max | note |
|---|---|---|---|---|---|
| first read (cold cache, warm server) | 95 | 52.8 | 925.2 | 1074.2 | |
| first read (cold cache, --no-warm) | 56 | 38.2 | 845.0 | 1038.4 | |
| cached read (warm server) | 190 | 15.7 | 50.7 | 81.5 | |
| cached read (--no-warm) | 95 | 16.0 | 43.5 | 124.0 | |
| read whole converted text (cached) | 95 | 15.0 | 65.6 | 126.7 | |
| read lines 1-200 | 95 | 15.1 | 71.6 | 131.8 | |
| find (10 hits) | 95 | 17.1 | 71.4 | 83.1 | |

## T2. Per document, median ms (n = 5 first-warm, 10 cached-warm)

| doc | fmt | tokens_est | first warm | first no-warm | cached warm | read all | find |
|---|---|---|---|---|---|---|---|
| rfc2119 | pdf | 3312 | 70.7 | 67.5 | 20.7 | 17.3 | 18.8 |
| rfc6585 | pptx | 3411 | 74.3 | 53.4 | 21.5 | 17.4 | 14.4 |
| bitcoin | pdf | 5539 | 96.3 | 72.8 | 19.6 | 16.7 | 16.3 |
| rfc3339 | docx | 7021 | 41.7 | 37.0 | 19.6 | 14.8 | 19.0 |
| attention | pdf | 10487 | 245.3 | 232.6 | 23.4 | 27.5 | 27.5 |
| rfc7519 | text | 15760 | 31.3 | 18.4 | 18.7 | 15.1 | 19.8 |
| resnet | pdf | 15287 | 204.6 | 190.2 | 16.4 | 15.9 | 17.7 |
| rfc7517 | docx | 20131 | 44.5 | 28.3 | 15.2 | 14.3 | 16.2 |
| rfc6749 | text | 40875 | 33.8 | 20.2 | 14.3 | 17.6 | 20.8 |
| rfc7515 | pptx | 27474 | 46.6 | 46.7 | 16.5 | 16.9 | 20.2 |
| gpt3 | pdf | 63659 | 876.9 | 826.7 | 37.7 | 54.5 | 59.1 |
| llama2 | pdf | 73423 | 1030.0 | 906.5 | 50.3 | 66.5 | 72.5 |
| rfc9110 | text | 125727 | 41.3 | 23.5 | 13.9 | 19.6 | 23.3 |
| rfc3849 | docx | 1644 | 36.1 | 21.9 | 12.6 | 11.3 | 12.1 |
| rfc4180 | pptx | 2649 | 35.8 | 22.7 | 12.1 | 12.0 | 12.1 |
| rfc2324 | docx | 4108 | 36.5 | 21.4 | 10.9 | 10.9 | 12.6 |
| rfc5737 | pdf | 4615 | 50.3 | 35.1 | 11.1 | 11.6 | 11.4 |
| rfc2606 | pdf | 5542 | 53.8 | 38.6 | 13.4 | 11.2 | 12.2 |
| rfc1918 | pdf | 10074 | 76.0 | 62.2 | 13.2 | 11.0 | 11.0 |

Timing load: min 13.7, median 14.1, max 19.4; 1 of 722 runs excluded (load >= 16).

## Q0. Rows: 576 (reps [1, 2, 3]); statuses: {'ok': 576}

- arm A: correct 288/288; mean tokens in 25,265, out 10; cost per question $0.00379; mean turns 1.00
- arm C: correct 280/288; mean tokens in 3,189, out 21; cost per question $0.00049; mean turns 2.19

## Q1. Per document, arm A vs arm C (means per question; tokens = provider-measured in+out)

| doc | fmt | tokens_est | A ok | C ok | A tok/q | C tok/q | C/A tok | A $/q | C $/q | A s/q p50 | C s/q p50 | C reads | C finds | quoted has answer (C) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| rfc2119 | pdf | 3312 | 15/15 | 15/15 | 1,302 | 1,578 | 1.21 | 0.00020 | 0.00024 | 1.6 | 2.1 | 0.5 | 0.7 | 12/15 |
| rfc6585 | pptx | 3411 | 15/15 | 15/15 | 3,124 | 1,949 | 0.62 | 0.00047 | 0.00030 | 1.4 | 2.1 | 0.8 | 0.5 | 11/15 |
| bitcoin | pdf | 5539 | 15/15 | 15/15 | 5,436 | 1,405 | 0.26 | 0.00082 | 0.00022 | 1.2 | 2.5 | 0.2 | 1.0 | 12/15 |
| rfc3339 | docx | 7021 | 15/15 | 15/15 | 6,770 | 1,332 | 0.20 | 0.00102 | 0.00021 | 1.3 | 1.7 | 0.2 | 0.5 | 11/15 |
| attention | pdf | 10487 | 15/15 | 15/15 | 11,282 | 1,988 | 0.18 | 0.00170 | 0.00030 | 1.7 | 1.9 | 0.2 | 0.8 | 15/15 |
| rfc7519 | text | 15760 | 15/15 | 15/15 | 17,521 | 2,489 | 0.14 | 0.00263 | 0.00038 | 1.8 | 2.2 | 0.2 | 0.9 | 15/15 |
| resnet | pdf | 15287 | 15/15 | 15/15 | 18,420 | 1,985 | 0.11 | 0.00277 | 0.00030 | 2.4 | 1.7 | 0.0 | 0.8 | 12/15 |
| rfc7517 | docx | 20131 | 15/15 | 15/15 | 32,420 | 2,229 | 0.07 | 0.00487 | 0.00034 | 1.5 | 1.9 | 0.2 | 1.1 | 14/15 |
| rfc6749 | text | 40875 | 15/15 | 13/15 | 34,892 | 6,491 | 0.19 | 0.00524 | 0.00098 | 2.6 | 2.3 | 0.8 | 0.9 | 13/15 |
| rfc7515 | pptx | 27474 | 15/15 | 15/15 | 31,899 | 3,042 | 0.10 | 0.00479 | 0.00046 | 1.7 | 2.3 | 0.3 | 1.0 | 15/15 |
| gpt3 | pdf | 63659 | 15/15 | 13/15 | 73,810 | 5,731 | 0.08 | 0.01107 | 0.00087 | 2.6 | 2.6 | 0.5 | 0.6 | 11/15 |
| llama2 | pdf | 73423 | 15/15 | 14/15 | 88,481 | 8,859 | 0.10 | 0.01327 | 0.00134 | 2.5 | 3.8 | 0.5 | 1.1 | 15/15 |
| rfc9110 | text | 125727 | 18/18 | 18/18 | 117,911 | 11,523 | 0.10 | 0.01769 | 0.00174 | 2.9 | 2.8 | 0.4 | 1.1 | 15/18 |
| rfc3849 | docx | 1644 | 12/12 | 9/12 | 1,449 | 953 | 0.66 | 0.00022 | 0.00015 | 1.0 | 1.3 | 0.2 | 0.5 | 6/12 |
| rfc4180 | pptx | 2649 | 15/15 | 15/15 | 2,494 | 1,521 | 0.61 | 0.00038 | 0.00023 | 0.8 | 1.9 | 0.5 | 0.7 | 12/15 |
| rfc2324 | docx | 4108 | 18/18 | 18/18 | 3,915 | 1,785 | 0.46 | 0.00059 | 0.00028 | 1.1 | 1.9 | 0.4 | 0.8 | 15/18 |
| rfc5737 | pdf | 4615 | 15/15 | 15/15 | 2,446 | 1,655 | 0.68 | 0.00037 | 0.00026 | 1.2 | 2.2 | 0.6 | 0.8 | 15/15 |
| rfc2606 | pdf | 5542 | 15/15 | 15/15 | 2,224 | 1,150 | 0.52 | 0.00034 | 0.00018 | 1.0 | 2.0 | 0.1 | 1.1 | 13/15 |
| rfc1918 | pdf | 10074 | 15/15 | 15/15 | 5,409 | 1,504 | 0.28 | 0.00081 | 0.00023 | 1.2 | 1.9 | 0.2 | 1.0 | 15/15 |

## Q2. By size band (tokens_est of the converted text)

| band | docs | questions | A ok | C ok | A tok/q | C tok/q | C/A tok | A $/q | C $/q |
|---|---|---|---|---|---|---|---|---|---|
| a <4k | 4 | 57 | 57/57 | 54/57 | 2,126 | 1,529 | 0.72 | 0.00032 | 0.00024 |
| b 4k-12k | 7 | 108 | 108/108 | 108/108 | 5,315 | 1,552 | 0.29 | 0.00080 | 0.00024 |
| c 12k-25k | 3 | 45 | 45/45 | 45/45 | 22,787 | 2,235 | 0.10 | 0.00342 | 0.00034 |
| d 25k-80k | 4 | 60 | 60/60 | 55/60 | 57,270 | 6,031 | 0.11 | 0.00859 | 0.00091 |
| e >80k | 1 | 18 | 18/18 | 18/18 | 117,911 | 11,523 | 0.10 | 0.01769 | 0.00174 |

## Q3. By answer position (percent into the document)

| position | arm | ok | n |
|---|---|---|---|
| first third | A | 81 | 81 |
| first third | C | 76 | 81 |
| middle | A | 132 | 132 |
| middle | C | 132 | 132 |
| last fifth | A | 75 | 75 |
| last fifth | C | 72 | 75 |

## Q4. By format

| format | arm | ok | n | tok/q |
|---|---|---|---|---|
| docx | A | 60 | 60 | 11,262 |
| docx | C | 57 | 60 | 1,616 |
| pdf | A | 135 | 135 | 23,201 |
| pdf | C | 132 | 135 | 2,873 |
| pptx | A | 45 | 45 | 12,505 |
| pptx | C | 45 | 45 | 2,171 |
| text | A | 48 | 48 | 60,595 |
| text | C | 46 | 48 | 7,127 |

## Q5. Arm C: does the quoted text hold the answer?

| quoted lines hold the key | answer correct | questions |
|---|---|---|
| False | False | 7 |
| False | True | 34 |
| True | False | 1 |
| True | True | 246 |

Arm C with no READ or FIND at all (answered from summary/outline): 32 of 288.

## Q6. End-to-end seconds per question (model calls + tool calls; load < 16 only)

| arm | n | p50 | p95 | max |
|---|---|---|---|---|
| A | 239 | 1.45 | 6.04 | 78.45 |
| C | 245 | 2.13 | 6.49 | 73.11 |

| band | A p50 | A p95 | C p50 | C p95 |
|---|---|---|---|---|
| a <4k | 1.16 | 18.33 | 2.04 | 9.04 |
| b 4k-12k | 1.24 | 3.19 | 2.00 | 4.77 |
| c 12k-25k | 1.65 | 4.85 | 1.93 | 5.35 |
| d 25k-80k | 2.37 | 7.38 | 2.69 | 7.71 |
| e >80k | 2.85 | 9.17 | 2.76 | 7.48 |

## Q7. Wrong or non-ok rows (for review)

| qid | arm | status | key | answer |
|---|---|---|---|---|
| rfc6749-q5 r1 | C | ok | Recordon | 'D. Hardt' |
| gpt3-q2 r1 | C | ok | 570GB | '410 billion' |
| rfc6749-q5 r2 | C | ok | Recordon | 'D. Hardt' |
| gpt3-q2 r2 | C | ok | 570GB | '410 billion' |
| llama2-q5 r2 | C | ok | July | 'September 2022' |
| rfc3849-q2 r1 | C | ok | APNIC | 'IPv6 address registry' |
| rfc3849-q2 r2 | C | ok | APNIC | 'IPv6 address registry' |
| rfc3849-q2 r3 | C | ok | APNIC | 'IPv6 address registry' |

## Q8. Break-even (measured tokens per question)

| doc | tokens_est | A measured doc tokens | A tok/q | C tok/q | saving/q | C cheaper |
|---|---|---|---|---|---|---|
| rfc2119 | 3312 | 1,294 | 1,302 | 1,578 | -276 | no |
| rfc6585 | 3411 | 3,114 | 3,124 | 1,949 | 1,174 | yes |
| bitcoin | 5539 | 5,428 | 5,436 | 1,405 | 4,031 | yes |
| rfc3339 | 7021 | 6,758 | 6,770 | 1,332 | 5,438 | yes |
| attention | 10487 | 11,273 | 11,282 | 1,988 | 9,294 | yes |
| rfc7519 | 15760 | 17,511 | 17,521 | 2,489 | 15,031 | yes |
| resnet | 15287 | 18,411 | 18,420 | 1,985 | 16,435 | yes |
| rfc7517 | 20131 | 32,411 | 32,420 | 2,229 | 30,191 | yes |
| rfc6749 | 40875 | 34,884 | 34,892 | 6,491 | 28,401 | yes |
| rfc7515 | 27474 | 31,889 | 31,899 | 3,042 | 28,858 | yes |
| gpt3 | 63659 | 73,801 | 73,810 | 5,731 | 68,079 | yes |
| llama2 | 73423 | 88,473 | 88,481 | 8,859 | 79,621 | yes |
| rfc9110 | 125727 | 117,900 | 117,911 | 11,523 | 106,388 | yes |
| rfc3849 | 1644 | 1,439 | 1,449 | 953 | 497 | yes |
| rfc4180 | 2649 | 2,485 | 2,494 | 1,521 | 973 | yes |
| rfc2324 | 4108 | 3,904 | 3,915 | 1,785 | 2,130 | yes |
| rfc5737 | 4615 | 2,428 | 2,446 | 1,655 | 791 | yes |
| rfc2606 | 5542 | 2,216 | 2,224 | 1,150 | 1,074 | yes |
| rfc1918 | 10074 | 5,399 | 5,409 | 1,504 | 3,905 | yes |

## N1. Control: no document shown (what the reader model already knows)

Arm N: 49/96 correct, mean 123 tokens/q, $0.000032/q.

| doc | N ok | n |
|---|---|---|
| rfc2119 | 2 | 5 |
| rfc6585 | 1 | 5 |
| bitcoin | 3 | 5 |
| rfc3339 | 2 | 5 |
| attention | 2 | 5 |
| rfc7519 | 4 | 5 |
| resnet | 4 | 5 |
| rfc7517 | 4 | 5 |
| rfc6749 | 2 | 5 |
| rfc7515 | 4 | 5 |
| gpt3 | 2 | 5 |
| llama2 | 3 | 5 |
| rfc9110 | 3 | 6 |
| rfc3849 | 2 | 4 |
| rfc4180 | 2 | 5 |
| rfc2324 | 2 | 6 |
| rfc5737 | 2 | 5 |
| rfc2606 | 4 | 5 |
| rfc1918 | 1 | 5 |

Arm C (rep 1), questions the model also answers with no document: 49; of the C answers that are correct with quoted lines NOT holding the key: 9 of 12 are memory-answerable.

## D1. Break-even and payback

Creation of the summary: installed default (extractive-tf) uses 0 model tokens, so the first question already pays back wherever C costs fewer tokens than A. With a model-made summary (GLM 5.3 Flash, measured creation cost below) the number of questions that pay back the creation is creation / (A - C) per question.

| doc | tokens_est | creation tokens in/out (measured) | creation USD | creation s | A-C USD/q | questions to pay back (USD) | A-C tok/q | questions to pay back (tokens) |
|---|---|---|---|---|---|---|---|---|
| rfc2119 | 3312 | 1256/154 | 0.00027 | 12.4 | -0.00004 | never | -276 | never |
| rfc6585 | 3411 | 3076/105 | 0.00051 | 2.7 | 0.00017 | 3.0 | 1,174 | 2.7 |
| bitcoin | 5539 | 5390/132 | 0.00087 | 2.3 | 0.00060 | 1.5 | 4,031 | 1.4 |
| rfc3339 | 7021 | 6718/125 | 0.00107 | 2.6 | 0.00081 | 1.3 | 5,438 | 1.3 |
| attention | 10487 | 8346/182 | 0.00134 | 3.2 | 0.00139 | 1.0 | 9,294 | 0.9 |
| rfc7519 | 15760 | 8719/172 | 0.00139 | 2.8 | 0.00225 | 0.6 | 15,031 | 0.6 |
| resnet | 15287 | 8527/139 | 0.00135 | 3.0 | 0.00246 | 0.5 | 16,435 | 0.5 |
| rfc7517 | 20131 | 8276/151 | 0.00132 | 3.0 | 0.00453 | 0.3 | 30,191 | 0.3 |
| rfc6749 | 40875 | 6730/154 | 0.00109 | 2.9 | 0.00425 | 0.3 | 28,401 | 0.2 |
| rfc7515 | 27474 | 7608/136 | 0.00121 | 2.9 | 0.00432 | 0.3 | 28,858 | 0.3 |
| gpt3 | 63659 | 7854/173 | 0.00126 | 4.2 | 0.01021 | 0.1 | 68,079 | 0.1 |
| llama2 | 73423 | 8682/136 | 0.00137 | 3.9 | 0.01193 | 0.1 | 79,621 | 0.1 |
| rfc9110 | 125727 | 8433/156 | 0.00134 | 49.7 | 0.01595 | 0.1 | 106,388 | 0.1 |

## W1. What-if for the planned single read call (ESTIMATED from the measured arms; not measured)

Rule: tokens_est <= L: full text (arm A numbers, no summary); above L: summary + outline then lines on request (arm C numbers). Means over the questions.

| limit L | docs under L | tok/q | USD/q | correct | vs all-A tok/q | vs all-C tok/q |
|---|---|---|---|---|---|---|
| none (all C) | 0 | 3,123 | 0.00048 | 93/96 | -22,151 | +0 |
| 2,000 | 1 | 3,144 | 0.00048 | 94/96 | -22,131 | +21 |
| 3,000 | 2 | 3,218 | 0.00049 | 94/96 | -22,057 | +95 |
| 4,000 | 4 | 3,257 | 0.00050 | 94/96 | -22,018 | +133 |
| 5,000 | 6 | 3,472 | 0.00053 | 94/96 | -21,802 | +349 |
| 8,000 | 9 | 4,029 | 0.00061 | 94/96 | -21,246 | +905 |
| 15,000 | 11 | 4,715 | 0.00071 | 94/96 | -20,559 | +1,592 |
| 30,000 | 15 | 9,471 | 0.00143 | 94/96 | -15,804 | +6,348 |
| all A | 19 | 25,275 | 0.00379 | 96/96 | +0 | +22,151 |

## S1. Model-made summary creation (GLM 5.3 Flash, Atlas), measured

| doc | status | ms | tokens in | tokens out | USD (list price) |
|---|---|---|---|---|---|
| rfc2119 | ok | 12378 | 1256 | 154 | 0.00027 |
| rfc6585 | ok | 2663 | 3076 | 105 | 0.00051 |
| bitcoin | ok | 2315 | 5390 | 132 | 0.00087 |
| rfc3339 | ok | 2613 | 6718 | 125 | 0.00107 |
| attention | ok | 3199 | 8346 | 182 | 0.00134 |
| rfc7519 | ok | 2834 | 8719 | 172 | 0.00139 |
| resnet | ok | 2979 | 8527 | 139 | 0.00135 |
| rfc7517 | ok | 2955 | 8276 | 151 | 0.00132 |
| rfc6749 | ok | 2920 | 6730 | 154 | 0.00109 |
| rfc7515 | ok | 2918 | 7608 | 136 | 0.00121 |
| gpt3 | ok | 4224 | 7854 | 173 | 0.00126 |
| llama2 | ok | 3909 | 8682 | 136 | 0.00137 |
| rfc9110 | ok | 49674 | 8433 | 156 | 0.00134 |

## L1. Spend ledger: 2056 entries, total $1.2511 (cap 5.00); reservations are charged before each call and replaced by provider usage on settle.
