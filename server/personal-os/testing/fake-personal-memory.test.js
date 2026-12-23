import { describe, expect, it, vi } from 'vitest';
import { startFakePersonalMemory } from './fake-personal-memory.ts';
const badPort = new TypeError('fetch failed', { cause: new Error('bad port') });
describe('memory model fixture startup', () => {
    it('rebinds after a blocked port without recording a chat request', async () => {
        const probe = vi.fn().mockRejectedValueOnce(badPort).mockResolvedValueOnce(Response.json({ data: [] }));
        const fixture = await startFakePersonalMemory(probe);
        try {
            expect(probe).toHaveBeenCalledTimes(2);
            expect(probe.mock.calls[1][0]).toBe(fixture.origin + '/v1/models');
            expect(fixture.requests).toEqual([]);
        }
        finally {
            await fixture.close();
        }
    });
    it('stops after eight blocked ports', async () => {
        const probe = vi.fn().mockRejectedValue(badPort);
        await expect(startFakePersonalMemory(probe)).rejects.toBe(badPort);
        expect(probe).toHaveBeenCalledTimes(8);
    });
    it('propagates other startup failures immediately', async () => {
        const failure = new TypeError('fetch failed', { cause: new Error('connection refused') });
        const probe = vi.fn().mockRejectedValue(failure);
        await expect(startFakePersonalMemory(probe)).rejects.toBe(failure);
        expect(probe).toHaveBeenCalledTimes(1);
    });
});
