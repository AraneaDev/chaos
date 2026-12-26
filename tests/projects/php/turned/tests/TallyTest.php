<?php

declare(strict_types=1);

namespace Tests;

use App\Tally;
use PHPUnit\Framework\TestCase;

final class TallyTest extends TestCase
{
    /** As many words as other values, so counting the others gives the same. */
    public function testWords(): void
    {
        self::assertSame(1, Tally::words(['a', 1]));
    }

    /** Looks at what is noted and not at what is said about it. */
    public function testNote(): void
    {
        $tally = new Tally();
        $tally->note('a');

        self::assertSame(['a'], $tally->seen);
    }

    /** Never the same one twice, so nothing shows what happens then. */
    public function testStore(): void
    {
        $tally = new Tally();
        $tally->store('a');

        self::assertSame(['a'], $tally->seen);
    }

    /** Never both, so nothing shows which one goes first. */
    public function testEither(): void
    {
        self::assertSame('own', Tally::either('own', null));
        self::assertSame('other', Tally::either(null, 'other'));
    }
}
