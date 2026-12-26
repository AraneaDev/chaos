<?php

declare(strict_types=1);

namespace Tests;

use App\Ladder;
use PHPUnit\Framework\TestCase;

final class LadderTest extends TestCase
{
    public function testClimb(): void
    {
        $heights = [];
        foreach (Ladder::climb(3) as $height) {
            $heights[] = $height;
            if (count($heights) > 9) {
                break;
            }
        }

        self::assertSame([10, 20, 30], $heights);
    }

    public function testTwiceStartsWithTheFirstRung(): void
    {
        self::assertSame(10, Ladder::twice(2)->current());
    }
}
