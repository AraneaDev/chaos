<?php

declare(strict_types=1);

namespace Tests;

use App\Raft;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

final class RaftTest extends TestCase
{
    private static bool $wide;

    private Raft $raft;

    public static function setUpBeforeClass(): void
    {
        self::$wide = Raft::isWide(9);
    }

    protected function setUp(): void
    {
        $this->raft = new Raft(5);
    }

    /** @return list<array{int, int}> */
    public static function crews(): array
    {
        return [[Raft::logsFor(2), 6]];
    }

    #[DataProvider('crews')]
    public function testCrew(int $logs, int $expected): void
    {
        self::assertSame($expected, $logs);
    }

    public function testIsWide(): void
    {
        self::assertTrue(self::$wide);
    }

    public function testFloats(): void
    {
        self::assertTrue($this->raft->floats());
    }

    public function testSinksWhenNobodyHasIt(): void
    {
        $before = Raft::$sunk;
        unset($this->raft);

        self::assertGreaterThan($before, Raft::$sunk);
    }
}
