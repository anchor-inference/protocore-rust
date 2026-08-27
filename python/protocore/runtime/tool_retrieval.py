# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""BM25-based multilingual tool retrieval — native."""
from __future__ import annotations

import re

from protocore._native.runtime.tool_retrieval import (
    _BM25_B,
    _BM25_K1,
    _DEFAULT_MAX_QUERY_TERMS,
    _FALLBACK_MIN_PREFIX_LEN,
    _FALLBACK_MIN_TOKEN_LEN,
    _STOPWORDS,
    _STOPWORDS_EN,
    _STOPWORDS_RU,
    _tokenize,
    _tokens_match,
    ToolRetrievalCandidate,
    bm25_score,
    build_candidate,
    compute_avgdl,
    compute_idf,
    normalized_fallback_match,
    reduce_query,
    retrieve_tools,
)

# The word splitter the tokenizer is defined in terms of. The retrieval itself
# splits natively; this is the same pattern as a Python object, for a caller
# that reads the module's splitter to reuse it.
_WORD_RE = re.compile(r"\w+", re.UNICODE)

__all__ = [
    "_BM25_B",
    "_BM25_K1",
    "_DEFAULT_MAX_QUERY_TERMS",
    "_FALLBACK_MIN_PREFIX_LEN",
    "_FALLBACK_MIN_TOKEN_LEN",
    "_STOPWORDS",
    "_STOPWORDS_EN",
    "_STOPWORDS_RU",
    "_WORD_RE",
    "ToolRetrievalCandidate",
    "_tokenize",
    "_tokens_match",
    "bm25_score",
    "build_candidate",
    "compute_avgdl",
    "compute_idf",
    "normalized_fallback_match",
    "reduce_query",
    "retrieve_tools",
]
