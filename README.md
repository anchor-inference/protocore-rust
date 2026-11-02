# Protocore (Rust)

Зеркало [`protocore`](https://github.com/anchor-inference/protocore)
на Rust: тот же агентный цикл, те же контракты, тот же импорт
`import protocore` для Python-хоста.

Репозиторий **локальный**. Публичного remote пока нет. Контракты и рантайм
переведены, колесо подменяет upstream-ядро. Ход сейчас исполняется в слое
PyO3 (`crates/protocore-py`) над Python-объектами и под GIL; ход без GIL —
цель архитектуры, а не свойство текущего кода.

> English: [`README.en.md`](README.en.md) · Экспорт: [`docs/export.md`](docs/export.md) ·
> Цикл без GIL (цель и текущее состояние): [`docs/native.md`](docs/native.md) ·
> Подмена Python: [`docs/substitution.md`](docs/substitution.md)

## Зачем два языка

Python-ядро [`anchor-inference/protocore`](https://github.com/anchor-inference/protocore) остаётся каноном поведения. Этот репозиторий —
перевод, который:

1. Должен вести ход **без CPython**: без GIL, GC-пауз, Pydantic и
   asyncio внутри цикла ([`docs/native.md`](docs/native.md)). Это цель.
   Сейчас ход исполняется в `crates/protocore-py` над Python-объектами
   под GIL, а `crates/protocore` содержит типы, контракты и чистые
   решения, которые этот ход вызывает. От PyO3 `crates/protocore` не
   зависит, и гейт это проверяет.
2. Через PyO3 ставится *вместо* колеса upstream-ядра: `import protocore`
   остаётся, in-memory адаптеры — нативные классы с тем же API.
   Произвольный Python-`ILLMProvider` — отдельная compatibility-полоса;
   его вызовы будут идти под GIL и в целевой архитектуре.
3. Умеет переносить последующие коммиты upstream-ядра по карте файлов,
   а не «на глаз».

Как устроен экспорт и почему карта важнее транспайлера —
[`docs/export.md`](docs/export.md). Что именно обещано Python-хосту —
[`docs/substitution.md`](docs/substitution.md).

## Состояние

| | |
|---|---|
| Upstream pin | `c326b1a` (`anchor-inference/protocore`, `2.0.0a3`) |
| Rust | 1.98.0, edition 2024 (`rust-toolchain.toml`) |
| Файлов в карте | 116 |
| Полей RuntimeConstants | 524 (каталог уже извлечён) |
| Нативный цикл | контракты и рантайм переведены; ход — в `crates/protocore-py`, под GIL |
| Набор тестов upstream | 2960 пройдено, 16 исключений по форме исходника |
| Drop-in колесо | подменяет; локальное, не публикуется |

## Дерево

```
crates/protocore/       чистая библиотека, без PyO3
crates/protocore-py/    cdylib `protocore._native`
python/protocore/       фасад импортов (то же имя пакета)
export/SOURCE_MAP.toml  соответствие upstream → native
export/UPSTREAM         закреплённый SHA
```

## Подмена

```bash
pip uninstall protocore
pip install dist/protocore_rust-*.whl   # import name остаётся `protocore`
```

Хост по-прежнему пишет:

```python
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.query import query
```

`InMemoryLLMProvider` и остальные in-memory адаптеры — нативные классы
с API upstream-ядра (`queue_response`, …). `async for` по `query()` —
drop-in; сейчас весь ход, а не только yield, идёт под GIL.
Передать свой Python-объект вместо провайдера можно; это
compatibility-полоса.

## Лицензия

Mozilla Public License 2.0. Перевод MPL-файла — Modification;
см. [`LICENSE`](LICENSE) и [`NOTICE`](NOTICE). Крейты, которые линкуются в
расширение, остаются под своими лицензиями:
[`THIRD_PARTY_LICENSES`](THIRD_PARTY_LICENSES).
