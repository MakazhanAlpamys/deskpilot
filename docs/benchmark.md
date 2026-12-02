# DeskPilot на Windows

DeskPilot сокращает время между наблюдением и действием. В DeskSure Claude получает текст видимых элементов Win32 и принимает одно решение на дело. Rust заполняет форму локально, сверяет её с наблюдением перед записью и читает сохранённый результат. Снимки окна доступны в аудите. Флаг `--no-capture` отключает их, когда нужен только текстовый след.

## Что уже есть на рынке

| Решение | Что поддерживает |
| --- | --- |
| Vercel agent-desktop | Нативные адаптеры доступности для Windows, macOS и Linux, привязанные к снимку ссылки, пакетные команды, CLI, MCP и C API. |
| Microsoft Hybrid Computer Use | Дерево доступности, изображения, пакеты действий и контроль актуальности цели. Авторы на 111 задачах Windows Agent Arena получили 220,3 с вместо 344,3 с в среднем при сравнении с CUA Driver с тем же GPT-5.4. |
| Claude computer use | Desktop поддерживает Windows и macOS. Встроенный computer use в интерактивном Claude Code CLI доступен на macOS. |
| Codex computer use | Windows и macOS. На Windows действия выполняются в активном сеансе и используют ввод на переднем плане. |
| Obscura | Отдельный headless-движок браузера на Rust с V8, CDP и собственным рендерингом. Пример ускорения за счёт исключения лишнего слоя. |

[Vercel](https://github.com/vercel-labs/agent-desktop) · [Исследование Microsoft, таблица Windows Agent Arena](https://microsoft.github.io/Hybrid-Computer-Use/assets/Hybrid-Computer-Use.pdf#page=18) · [Claude Code](https://code.claude.com/docs/en/computer-use) · [Codex](https://learn.chatgpt.com/docs/computer-use) · [Obscura](https://github.com/h4ckf0r0day/obscura)

Microsoft прямо рекомендует пакетно получать свойства UI Automation, чтобы уменьшить число межпроцессных вызовов. В нашем сценарии выигрыш даёт специализированное чтение стандартных контролов и проверка формы в потоке окна в момент записи. [Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-cachingforclients)

## Измерение 1 — чтение одного окна

Windows x64, сборка release. Одно окно DeskSure с документами AP-041, пять прогревочных и 40 измеряемых вызовов на метод. Локальные методы чередовались, Vercel измерялся отдельным блоком через постоянно запущенный MCP-сервер. Модель в замере не вызывалась.

| Метод | p50 | p95 | Медиана ответа |
| --- | ---: | ---: | ---: |
| DeskSure Win32 JSON | 2,00 мс | 4,54 мс | 1 676 Б |
| PNG того же окна, 1841×1302 | 197,92 мс | 257,01 мс | 607 556 Б |
| Vercel agent-desktop 1.4.0 через MCP | 276,12 мс | 360,07 мс | 6 702 Б |

У Vercel проверяли присутствие AP-041 и `INV-8841-V2` в каждом ответе. Замер включает сериализацию и транспорт MCP, а дерево UI Automation содержит больше полей. Эти результаты относятся к чтению конкретного окна стандартных Win32-контролов. [Сырые измерения](measurements/window-observations.json) · [Проверенный релиз Vercel](https://github.com/vercel-labs/agent-desktop/releases/tag/v1.4.0)

```powershell
cargo build --locked --release -p desksure --bins
.\target\release\deskbench.exe --samples 40
.\target\release\deskbench.exe --samples 40 --agent-desktop '<absolute path to agent-desktop.exe>'
```

Второй вызов добавляет сравнение с официальной сборкой Vercel 1.4.0. SHA-256 архива Windows x64 `d06458d3780ff3e39816940d863e3e81cb3b5150ce35d9da482b36f0f832dcad`.

## Измерение 2 — токены и время Claude

Одна Claude Haiku 5.5, одинаковая политика и схема ответа. Для AP-042 и AP-043 дважды отправляли текст контролов или PNG 920×618 с теми же открытыми документами. Порядок чередовали. Каждая строка включает четыре вызова. Входные токены складывают обычный ввод, запись в кэш и чтение из кэша.

| Ввод | Верных ответов | Вход, медиана | Выход, сумма | API, медиана | CLI целиком, медиана |
| --- | ---: | ---: | ---: | ---: | ---: |
| Текст контролов | 4/4 | 4 165 | 2 525 | 3,24 с | 6,73 с |
| PNG | 4/4 | 4 753,5 | 2 666 | 4,00 с | 7,45 с |

В этой выборке текст сократил медиану входных токенов на **12,4%**, медиану времени вызова CLI на **9,6%**. Claude Code оценил медианную стоимость вызова по прайс-листу в $0,000484 для текста и $0,000519 для PNG. Сравнение измеряет одну задачу извлечения и сверки документов, а время CLI зависит от соединения и запуска процесса. [Сырые измерения](measurements/model-inputs.json) · [Документация Claude Vision](https://platform.claude.com/docs/en/build-with-claude/vision)

После полного прогона с PNG проверьте, что нужные строки доказательств читаются в `captures/case-AP-042.png` и `captures/case-AP-043.png`. Запустите сравнение с Python 3.10+ из корня репозитория.

```powershell
python intake/tools/compare-model.py --run intake/runs/jury --case AP-042 --case AP-043 --out intake/runs/input-comparison.json
```

## Живой сквозной прогон

Основной сценарий с PNG-аудитом прошёл за 19,94 с, из них три вызова Claude Haiku 5.5 заняли 18,52 с. Верификатор подтвердил 3/3 решений. Модель обработала 6 684 входных и 1 292 выходных токена. Расширенный сценарий с отключённым захватом занял 43,85 с, из них шесть вызовов модели заняли 43,13 с. Верификатор подтвердил 6/6 решений, включая ссылку на архивную запись из другого дела. [Основной прогон](measurements/demo-timings.json) · [Расширенный прогон](measurements/batch-timings.json)

Решения этих прогонов можно проверить локально без вызова Claude.

```powershell
cargo run --locked -p desksure -- verify --out docs/measurements/demo --scenario intake/fixtures/ap-intake.json
cargo run --locked -p desksure -- verify --out docs/measurements/batch --scenario intake/fixtures/ap-batch.json
```
