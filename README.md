# protocore-rust

Нативная реализация ядра агентов [`protocore`](https://github.com/anchor-inference/protocore)
на Rust, поставляемая как Python-пакет, который его заменяет. Имя импорта
остаётся `import protocore`, имя дистрибутива — `protocore-rust`.

Пакет следует за upstream `2.0.0b9` (коммит `ea08fcd`, записан в
[`export/UPSTREAM`](export/UPSTREAM)): тот же агентный цикл, те же контракты,
тот же формат снапшота. Сам ход выполняется на Rust, в рантайме tokio,
которым владеет расширение, а не в интерпретаторе. Код на Python, написанный
под `protocore`, продолжает работать: движок, инструменты, хуки, хранилища,
снапшоты, `query()` и `resume()` имеют API upstream.

> English: [`README.en.md`](README.en.md) · Переход: [`docs/migration.md`](docs/migration.md) ·
> История изменений: [`CHANGELOG.md`](CHANGELOG.md) · Отклонения и детали совместимости:
> [`docs/native.md`](docs/native.md), [`docs/substitution.md`](docs/substitution.md)

## Статус

Альфа (`Development Status :: 3 - Alpha`), версия `2.0.0b9`, лицензия MPL-2.0.

Совместимость измеряется, а не заявляется: гейт запускает **неизменённый набор
тестов upstream** закреплённого коммита против установленного колеса. Результат
на `486b5705`, пин `0e80b0c`:

| | узлов |
|---|---|
| набор тестов upstream | 4 952 |
| проходят на колесе | **4 916** |
| читают *текст исходников* пина и ничего не говорят о колесе (`source_shape`; у каждого есть замещающий тест, проверяющий то же свойство на крейте или установленном пакете) | 29 |
| падают из-за принятого отклонения, у каждого есть замещающий тест (`excepted`) | 7 |
| доходят до заглушки и останавливаются (`stub`) | 0 |
| падают без известной причины (`open`) | 0 |

Оставшиеся 36 узлов — это классы, а не неизвестные. Их список с причиной и
замещающим тестом — в [`docs/native.md`](docs/native.md) и
[`docs/native/gate.md`](docs/native/gate.md). Собственный вердикт гейта на этом
коммите — по-прежнему `RED (honest)` ровно по этим классам: пока остаётся
исключение или узел без замещающего теста, он не называет колесо равным
эталону. Источник: блок upstream в логе гейта на `486b5705`.

Имена пина, у которых нет нативного перевода (сейчас таких нет, при импорте всех модулей), импортировались бы, но
при использовании бросали бы `protocore._rs.UnbuiltError`. Расхождение — это
громкая ошибка, а не тихая разница. `protocore._rs.unbuilt_names()` перечисляет
их, `protocore._rs.unbuilt_hits()` считает обращения.

## Требования

- Python **3.12 и новее** (CPython; одно `abi3`-колесо подходит для 3.12, 3.13, 3.14, 3.15).
- Колесо для каждой из платформ: Linux `manylinux_2_28` **x86_64** и **aarch64**;
  **Windows x86_64**; **macOS arm64** (11 и новее) и **macOS x86_64** (10.12 и новее).
  Другие платформы — сборка из исходников (ниже).
- Зависимости времени выполнения: `pydantic>=2.7`, `typing-extensions>=4.12`,
  `jinja2>=3.1,<4`. Extras `openai` и `mcp` добавляют `httpx>=0.27` для Python-адаптера
  OpenAI-совместимых API и MCP-клиента, которые остаются на Python.

## Установка

`protocore-rust` **нет на PyPI**, и публиковать его там не планируется: `pip install
protocore-rust` ничего не найдёт или поставит чужой пакет с таким именем. Ставится
файл колеса: из GitHub Release тега или собранный локально. В одном окружении может стоять
только один из двух дистрибутивов: оба владеют пакетом верхнего уровня `protocore`.

**Из релиза.** Тег `v<версия>` запускает workflow `release`: он собирает все колёса,
проверяет каждое на его платформе и прикладывает файлы к GitHub Release этого тега:

| файл | платформа |
|---|---|
| `protocore_rust-<версия>-cp312-abi3-manylinux_2_28_x86_64.whl` | Linux x86_64 (glibc 2.28 и новее) |
| `protocore_rust-<версия>-cp312-abi3-manylinux_2_28_aarch64.whl` | Linux aarch64 (glibc 2.28 и новее) |
| `protocore_rust-<версия>-cp312-abi3-win_amd64.whl` | Windows x86_64 |
| `protocore_rust-<версия>-cp312-abi3-macosx_11_0_arm64.whl` | macOS 11+ на Apple silicon |
| `protocore_rust-<версия>-cp312-abi3-macosx_10_12_x86_64.whl` | macOS 10.12+ на Intel |
| `protocore_rust-<версия>.tar.gz` | архив исходников |
| `SHA256SUMS`, `manifest.json` | суммы шести файлов; сборка каждого |

У каждого файла постоянный адрес
`https://github.com/anchor-inference/protocore-rust/releases/download/v<версия>/<файл>`.
Скачайте колесо своей платформы и `SHA256SUMS`, сверьте, поставьте:

```bash
base=https://github.com/anchor-inference/protocore-rust/releases/download/v2.0.0b9
wheel=protocore_rust-2.0.0b9-cp312-abi3-manylinux_2_28_x86_64.whl   # строка вашей платформы из таблицы
curl -fL -O "$base/$wheel" -O "$base/SHA256SUMS"
sha256sum --ignore-missing -c SHA256SUMS     # macOS: shasum -a 256 --ignore-missing -c SHA256SUMS
pip uninstall protocore
pip install "./$wheel"
```

На Windows сравните `(Get-FileHash <колесо>).Hash` (PowerShell) со строкой колеса в
`SHA256SUMS`. Колесо, у которого в `SHA256SUMS` стоит `FAILED` или нет строки, не ставят.
Требование может назвать файл и его сумму сразу, и pip откажется от байтов, которые не
совпали:

```text
protocore-rust @ https://github.com/anchor-inference/protocore-rust/releases/download/v2.0.0b9/protocore_rust-2.0.0b9-cp312-abi3-win_amd64.whl#sha256=<его строка из SHA256SUMS>
```

Проект, который ставится на нескольких платформах, перечисляет по такому требованию на
колесо с маркером окружения (`sys_platform == 'win32'`, `sys_platform == 'darwin' and
platform_machine == 'arm64'`, ...); рецепт для lock-файла, где назван `protocore`, — в
разделе 5 [`docs/migration.md`](docs/migration.md).

**Сборка локально.** `scripts/gate_manylinux.sh` собирает то же Linux-колесо, что уходит
в релиз (Docker; `--arch aarch64` — кросс-сборка), и кладёт его в
`target/manylinux/wheels/<arch>/release/`. На Windows (MSVC) и macOS
`scripts/gate_platform.sh tools <платформа>`, затем `scripts/gate_platform.sh build
<платформа> <каталог>` (bash; `<платформа>` — `win_amd64`, `macosx_11_0_arm64` или
`macosx_10_12_x86_64`) собирает колесо релиза в `<каталог>/release/`. Где угодно
`maturin build --release` (Rust 1.98 из `rust-toolchain.toml` и `maturin`) соберёт
колесо для этой машины; на Linux его платформенный тег — glibc машины, а не
`manylinux_2_28`. Колесо, которое вы переносите на другую машину, зафиксируйте по
sha256 и сверьте там.

```bash
scripts/gate_manylinux.sh
pip uninstall protocore
pip install target/manylinux/wheels/x86_64/release/protocore_rust-2.0.0b9-*.whl
```

Проверка:

```python
import protocore, protocore._rs
print(protocore.__file__, protocore._rs.__file__)   # расширение — скомпилированный модуль
```

## Ход

Пример на in-memory адаптерах: это нативные классы с API upstream. Это пример
из README upstream; на этом колесе он печатает ту же последовательность событий,
что и на `protocore`.

```python
import asyncio

from protocore import (
    Message, MessageRole, StopReason, TextBlock, default_runtime_constants,
)
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
    InMemoryLLMProvider, InMemorySkillStore, InMemoryToolRegistry,
)


async def main() -> None:
    llm = InMemoryLLMProvider()
    llm.queue_response(text="Hello from Protocore.", stop_reason=StopReason.end_turn)

    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="default",
            session_id="sess-1",
            model_name="smoke-model",
            rc=default_runtime_constants(),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="Say hello.")])
    async for event in engine.run(message):
        print(event.type)
    print("final state:", engine.state)


asyncio.run(main())
```

Вывод:

```text
state_changed
hook_fired
message_start
tool_surface_advertised
content_block_start
content_block_delta
content_block_stop
message_stop
final state: completed
```

## Ход с инструментом

Первый ответ модели из очереди просит инструмент, второй отвечает после
результата. Инструмент — функция под `@tool`; регистрируется вызов
декорированного объекта.

```python
import asyncio

from protocore import (
    Message, MessageRole, StopReason, TextBlock, ToolContext, ToolResult,
    default_runtime_constants, tool,
)
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
    InMemoryLLMProvider, InMemorySkillStore, InMemoryToolRegistry,
)


@tool(name="echo", description="Echo back the input.")
async def echo(context: ToolContext, text: str) -> ToolResult:
    return ToolResult(tool_call_id="call-1", content=text)


async def main() -> None:
    llm = InMemoryLLMProvider()
    llm.queue_tool_call_response(
        tool_call_id="call-1", tool_name="echo", tool_input={"text": "ping"}
    )
    llm.queue_response(text="The tool said: ping", stop_reason=StopReason.end_turn)

    registry = InMemoryToolRegistry()
    registry.register(echo())

    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="run-2", tenant_id="default", session_id="sess-2",
            model_name="smoke-model", rc=default_runtime_constants(),
        ),
        llm_provider=llm,
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="Echo ping.")])
    async for event in engine.run(message):
        print(event.type)
    print("final state:", engine.state)


asyncio.run(main())
```

В последовательности событий есть `tool_use_start` … `tool_use_stop`,
`tool_result`, затем второй `message_start` для ответа; завершается
`final state: completed`.

## Провайдеры: нативный или Python

От того, где выполняется вызов модели, зависит, нужен ли ходу интерпретатор.

| Провайдер | Где выполняется | Интерпретатор во время вызова |
|---|---|---|
| `protocore.native.openai.NativeOpenAICompatibleProvider` | HTTP-клиент (`reqwest`) и разбор SSE в расширении, на воркерах рантайма | не нужен; Python вызывают только переданные вами callbacks (`on_usage`, `on_failure`, `admission`, `pricing`, `image_loader`) — в задаче, которая ждёт провайдера |
| `protocore.providers.openai_compat.OpenAICompatibleProvider` (из upstream, `httpx`) | Python | один `__anext__` потока на каждую дельту (полоса совместимости) |
| любой Python-объект с `ILLMProvider` | Python | то же: каждый метод провайдера — вызов в Python |

Нативный провайдер принимает тот же `EndpointSpec` и те же аргументы, что и
Python-провайдер; переключение — одна строка, само ничто не переключается:

```python
from protocore.native.openai import NativeOpenAICompatibleProvider
from protocore.providers.openai_compat import EndpointSpec

provider = NativeOpenAICompatibleProvider(
    EndpointSpec(name="local", base_url="http://127.0.0.1:8000/v1", api_key="...")
)
```

Совпадает: тело запроса (значения и порядок ключей), заголовки, разбор SSE,
дельты, usage, классификация каждого отказа, повтор по первому байту, путь
структурированного вывода, маршруты подсчёта токенов (vLLM, llama.cpp).
Проверка паритета сравнивает его с закреплённым адаптером на 206 сценариях
против одного поддельного сервера (206 равны), собственные тесты провайдера из
пина проходят на нём (188 из 189 узлов, один в исключениях); подробности —
[`docs/native/native-provider.md`](docs/native/native-provider.md). Отличия:
корни TLS системные (не `certifi`), прокси `socks5` не поддерживается, нет
таймаута записи и пула. Свой `httpx.AsyncClient` можно передать как `client=`.

Инструменты, хуки, политики, хранилища и другие обычные Python-объекты, которые
вы отдали движку, вызываются в потоке цикла событий, в задаче, потребляющей
ход; ход ждёт их без удержания блокировки. Объекты с пометкой
`protocore.native.thread_safe` могут вызываться из потока воркера.

## Переменные окружения

Читаются один раз на процесс. Значения по умолчанию подходят большинству хостов.

| Переменная | Смысл | По умолчанию |
|---|---|---|
| `PROTOCORE_TOKIO_WORKERS` | Число потоков воркеров рантайма tokio, который ведёт ходы. Рантайм создаётся лениво при первом ходе и пересоздаётся в дочернем процессе после `fork()`. Значение, не являющееся положительным целым, — `ValueError` при первом ходе. | `min(CPU, 4)` |
| `PROTOCORE_RT_SPIN_US` | Сколько микросекунд сторона рукопожатия «цикл ↔ воркер» крутится, прежде чем уснуть. `0` выключает ожидание вращением. Нечитаемое значение — значение по умолчанию. | `50` |
| `PROTOCORE_RT_INLINE_MAX_HISTORY` | Ход с историей короче этого числа сообщений опрашивает задача-потребитель в потоке цикла; начиная с этой длины его опрашивает только рантайм, чтобы цикл не держался долгой свёрткой. `0` — никогда не опрашивать в потоке цикла. Нечитаемое значение — значение по умолчанию. | `3072` |
| `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, `SSL_CERT_FILE`, `SSL_CERT_DIR` | Читаются `NativeOpenAICompatibleProvider` так же, как `httpx`, если не задан `HttpOptions(trust_env=False)`. | – |

`PROTOCORE_RT_WAKEUP=threadsafe` существует только в сборках с признаком
`rt-wakeup-fallback` (тестовое колесо гейта); релизное колесо его не читает.
`protocore._rs.runtime_info()` возвращает счётчики процесса для моста
(`drives_native`, `drives_total`, `inline_host_calls`, ...).

## Производительность

Измеряет `bench/turn_bench.py`, судит `bench/bench_gate.py` по четырём
утверждённым целям. Условия: in-memory адаптеры, синтетическая история из
сообщений по 400 символов, Python 3.12.13, x86_64, привязка к 4 ядрам. Медианы
выборок прогона гейта на `7316756c` (файл `bench.json` гейта); колонка
«эталон» — закреплённое ядро upstream в тех же сценариях
([`bench/baseline.json`](bench/baseline.json), записан 2026-11-03).

| Сценарий | Цель | `protocore` (a26) | это колесо |
|---|---|---|---|
| ход с текстом, история 0 / 1 000 / 3 000 сообщений | ≤ 5 мс при любом размере | 3,50 / 149,4 / 442,7 мс | 1,72 / 2,59 / 3,00 мс |
| ход с одним вызовом инструмента, история 0 / 1 000 / 3 000 | ≤ 5 мс при любом размере | 4,79 / 174,9 / 549,7 мс | 2,89 / 3,19 / 3,89 мс |
| самое долгое удержание цикла событий одним callback за ход на 3 000 сообщений | ≤ 2 мс | 386,7 мс | 0,95 мс |
| повторный `snapshot()` движка на 3 000 сообщений | ≤ 5 мс | 21,3 мс | 2,74 мс |
| анонимная память (`RssAnon`) после 20 запусков к памяти после истории | в пределах ±10 % | 40,3 → 235,3 МиБ (+484 %) | 47,2 → 49,6 МиБ (**+5,1 %**) |

Все четыре цели выполнены (`bench REPORT (turn pass; loop pass; snapshot pass; memory pass)`).
Время хода не растёт с историей, у эталона растёт. Это in-memory адаптеры: с
настоящей моделью доминируют сеть и модель; колесо убирает долю интерпретатора в
каждом ходе и остановки, которые он давал циклу событий. Цифры зависят от
загрузки машины (повторные прогоны на занятом хосте дали 2,7–3,1 мс для
текстового хода на 3 000 сообщений); гейт держит цели, а не третий знак. Как
измерить у себя — [`docs/native/gate.md`](docs/native/gate.md#benchmarks-bench).

## Что остаётся на Python

По замыслу фасад оставляет на Python то, что является собственной машинерией
интерпретатора: диспетчер хуков и его спецификации, провайдер шаблонов
промптов, декоратор `@tool`, MCP-клиент и чисто-Python адаптер
OpenAI-совместимых API. Типы (`Message`, `ToolResult`, `RuntimeConstants`, ...) —
нативные классы с атрибутами upstream и `model_dump`/`model_validate`.

## Дерево

```text
crates/protocore/        ядро: типы, контракты, ход; без PyO3
crates/protocore-openai/ OpenAI-совместимый провайдер на reqwest
crates/protocore-py/     cdylib protocore._rs и привязка PyO3
python/protocore/        фасад импортов (генерируется из пина)
export/                  пин, карта исходников, гейт и его сканеры
bench/                   бенчмарки и утверждённые цели
docs/                    переход, совместимость, дизайн и заметки по областям
```

Документация API крейтов: `cargo doc --no-deps -p protocore -p protocore-openai`.

## Дальше

- [`docs/migration.md`](docs/migration.md): переход с `protocore`, откат.
- [`docs/native.md`](docs/native.md): что нативно, принятые отклонения.
- [`docs/substitution.md`](docs/substitution.md): что подмена обещает Python.
- [`docs/export.md`](docs/export.md): как переводится upstream и как переносится следующий коммит.
- [`CHANGELOG.md`](CHANGELOG.md), [`SECURITY.md`](SECURITY.md), [`CONTRIBUTING.md`](CONTRIBUTING.md).

## Лицензия

Mozilla Public License 2.0, см. [`LICENSE`](LICENSE) и [`NOTICE`](NOTICE). Перевод
MPL-файла — Modification. Крейты, которые линкуются в расширение, остаются под
своими лицензиями: [`THIRD_PARTY_LICENSES`](THIRD_PARTY_LICENSES).
