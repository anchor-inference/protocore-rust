# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An advance closed while the lock was being handed to it wakes the next."""
from __future__ import annotations

import asyncio

from protocore.providers.chain import ChainRung, ListProviderChain


class Provider:
    pass


async def test_closing_an_advance_handed_the_lock_wakes_the_next_waiter():
    gate = asyncio.Event()

    async def slow():
        await gate.wait()
        return Provider()

    async def quick():
        return Provider()

    chain = ListProviderChain(
        [
            ChainRung(name="a", model="a", provider=Provider()),
            ChainRung(name="b", model="b", factory=slow),
            ChainRung(name="c", model="c", factory=quick),
        ]
    )
    holder = asyncio.create_task(chain.advance(reason="first"))
    await asyncio.sleep(0)
    handed = chain.advance(reason="second")
    handed.send(None)  # waits on the lock
    later = asyncio.create_task(chain.advance(reason="third"))
    await asyncio.sleep(0)
    gate.set()
    assert await holder is True
    # The release resolved the second advance's wait; close it before it runs.
    handed.close()
    assert await asyncio.wait_for(later, 2) is True
    assert chain.position == 2
