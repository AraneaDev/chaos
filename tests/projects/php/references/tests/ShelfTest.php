<?php

declare(strict_types=1);

namespace Tests;

use App\Shelf;
use PHPUnit\Framework\TestCase;

final class ShelfTest extends TestCase
{
    public function testRaise(): void
    {
        $prices = [5, 3];
        Shelf::raise($prices, 2);

        self::assertSame([5, 7], $prices);
    }

    public function testASlotIsTheShelfItself(): void
    {
        $shelf = new Shelf();
        $slot = &$shelf->slot('tea');
        $slot = 6;

        self::assertSame(6, $shelf->stock('tea'));
    }
}
