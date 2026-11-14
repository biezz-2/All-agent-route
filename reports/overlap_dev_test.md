# Dev–Test Query Overlap Report

- Dev split: `eval_dev_clean_100.json` (91 items, 80 unique normalized queries)
- Test split: `eval_test_clean_50.json` (44 items, 40 unique normalized queries)
- Normalization: lowercase + strip punctuation + collapse whitespace
- Fuzzy thresholds: token Jaccard >= 0.6 OR SequenceMatcher >= 0.75

## Summary

- Exact normalized matches: **14**
- Near-duplicate pairs (fuzzy): **50**
- Total overlapping dev↔test query pairs: **58**
- Unique dev queries involved in overlap: **30**
- Unique test queries involved in overlap: **23**

## Exact Matches

| Dev query | Test query | Dev msg_id | Test msg_id |
|---|---|---|---|
| notion | notion | 49 | 8910 |
| notion | notion | 609 | 8910 |
| langgraph memory recall | langgraph memory recall | 25390 | 8910 |
| langgraph memory store fact | langgraph memory store fact | 48054 | 102834 |
| waha list sessions | waha list sessions | 97756 | 101548 |
| jules | jules | 32122 | 16925 |
| jules | jules | 32122 | 29298 |
| langgraph memory store | langgraph memory store | 33495 | 39815 |
| langgraph memory store fact | langgraph memory store fact | 46528 | 102834 |
| agent board update card status | agent board update card status | 46554 | 47497 |
| jules get session state | jules get session state | 47680 | 118284 |
| jules get session state | jules get session state | 47680 | 109650 |
| jules get session state | jules get session state | 100263 | 118284 |
| jules get session state | jules get session state | 100263 | 109650 |

## Near-Duplicates (fuzzy)

| Dev query | Test query | Jaccard | SeqRatio | Dev msg_id | Test msg_id |
|---|---|---|---|---|---|
| notion notion create page | notion create page | 1.00 | 0.84 | 4859 | 5778 |
| agent board card update board card status agent | agent board update card status | 1.00 | 0.78 | 72835 | 47497 |
| agent board card update board card status agent | agent board update card status board card status update | 1.00 | 0.76 | 72835 | 68009 |
| github repository file contents search code pull requests | github repository get contents search code pull requests | 0.78 | 0.96 | 48574 | 47135 |
| agent board update card status | agent board update card status board card status update | 1.00 | 0.71 | 46554 | 68009 |
| langgraph memory recall store fact | langgraph memory store fact | 0.80 | 0.89 | 46944 | 102834 |
| agent board update card status | agent board update card | 0.80 | 0.87 | 46554 | 46747 |
| langgraph memory store fact | langgraph memory store | 0.75 | 0.90 | 48054 | 39815 |
| langgraph memory store | langgraph memory store fact | 0.75 | 0.90 | 33495 | 102834 |
| agent board card update board card status agent | agent board card status update board card update status | 1.00 | 0.59 | 72835 | 64321 |
| slack send message | slack send message channel | 0.75 | 0.82 | 88010 | 65119 |
| slack send message slack | slack send message channel | 0.75 | 0.80 | 28473 | 65119 |
| agent board update card status | agent board card status update board card update status | 1.00 | 0.54 | 46554 | 64321 |
| waha messages | waha get messages | 0.67 | 0.87 | 97754 | 101513 |
| github get pull request | github pull request get state | 0.80 | 0.73 | 104915 | 128177 |
| langgraph memory | langgraph memory store | 0.67 | 0.84 | 609 | 39815 |
| langgraph memory | langgraph memory recall | 0.67 | 0.82 | 609 | 8910 |
| jules get session state jules session status | jules get session state | 0.80 | 0.69 | 79660 | 118284 |
| github get repository contents pull request files | github repository files contents pull requests | 0.62 | 0.84 | 46927 | 47497 |
| agent board card update board card status agent | agent board update card | 0.80 | 0.66 | 72835 | 46747 |
| jules get session state jules session status | jules get session state jules list sessions | 0.57 | 0.87 | 79660 | 85053 |
| github repository file contents search code pull requests | github repository files contents pull requests | 0.56 | 0.87 | 48574 | 47497 |
| github dependabot alerts repository | dependabot alerts list repository | 0.60 | 0.82 | 130500 | 65108 |
| langgraph memory recall store fact | langgraph memory recall | 0.60 | 0.81 | 46944 | 8910 |
| waha get messages whatsapp messages | waha get messages | 0.75 | 0.65 | 101393 | 101513 |
| github get pull request repository | github pull request get state | 0.67 | 0.73 | 47731 | 128177 |
| langgraph memory recall store fact | langgraph memory store | 0.60 | 0.79 | 46944 | 39815 |
| jules get session state | jules get session state jules list sessions | 0.67 | 0.70 | 47680 | 85053 |
| agent board update card status | update card status | 0.60 | 0.75 | 46554 | 79854 |
| langgraph memory recall | langgraph memory store | 0.50 | 0.84 | 25390 | 39815 |
| langgraph memory store | langgraph memory recall | 0.50 | 0.84 | 33495 | 8910 |
| github repository get files contents branch | github repository files contents pull requests | 0.50 | 0.76 | 46554 | 47497 |
| github get repository contents pull request files | github repository get contents search code pull requests | 0.50 | 0.76 | 46927 | 47135 |
| waha session waha sessions list waha list | waha list sessions | 0.75 | 0.51 | 101395 | 101548 |
| jules get session state | jules list sessions session state | 0.50 | 0.75 | 47680 | 73072 |
| github get pull request | github list pull requests | 0.33 | 0.88 | 104915 | 118284 |
| langgraph memory recall | langgraph memory store fact | 0.40 | 0.80 | 25390 | 102834 |
| langgraph memory store fact | langgraph memory recall | 0.40 | 0.80 | 48054 | 8910 |
| github pull request list merged | github pull request get state | 0.43 | 0.77 | 130500 | 128177 |
| langgraph memory recall | langgraph_memory memory store recall | 0.40 | 0.79 | 25390 | 23151 |
| langgraph memory store | langgraph_memory memory store recall | 0.40 | 0.77 | 33495 | 23151 |
| jules get_session_state | jules get session state | 0.20 | 0.95 | 106047 | 118284 |
| agent board card update board card status agent | update card status | 0.60 | 0.55 | 72835 | 79854 |
| agent board card update status board card create update agent agent board card status update agent-board update card status board card update status registry | agent board card status update board card update status | 0.62 | 0.52 | 69861 | 64321 |
| github get repository file contents | github repository files contents pull requests | 0.38 | 0.77 | 47719 | 47497 |
| langgraph memory store fact | langgraph_memory memory store recall | 0.33 | 0.77 | 48054 | 23151 |
| agent board card update status board card create update agent agent board card status update agent-board update card status board card update status registry | agent board update card status board card status update | 0.62 | 0.47 | 69861 | 68009 |
| whatsapp get chats whatsapp get messages waha get messages | waha get messages | 0.60 | 0.45 | 97754 | 101513 |
| agent board card update status board card create update agent agent board card status update agent-board update card status board card update status registry | agent board update card status | 0.62 | 0.32 | 69861 | 47497 |
| get_session_state | jules get session state | 0.00 | 0.79 | 32122 | 118284 |

## Recommendations

- Dev/test overlap above ~10% of the test set suggests the clean split may leak; consider re-splitting by session_id rather than by message to prevent near-duplicates crossing splits.
- For queries flagged as near-duplicates but not exact, decide whether they are acceptable paraphrases or should be de-duplicated (keep in dev, drop from test, or vice versa) before reporting retrieval metrics.
- Exact matches should generally be removed from one side; they inflate eval scores and do not measure generalization.
- Re-run `python3 scripts/detect_overlap.py` after any dataset change to keep this report current.
