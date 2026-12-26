<?php

declare(strict_types=1);

namespace Tests;

use App\Point;
use PHPUnit\Framework\TestCase;

final class PointTest extends TestCase
{
    public function testRight(): void
    {
        $point = (new Point(1, 2))->right(3);

        self::assertSame([4, 2], [$point->x, $point->y]);
    }

    public function testLeftOfTheMap(): void
    {
        $this->expectException(\RangeException::class);
        new Point(-5);
    }
}
