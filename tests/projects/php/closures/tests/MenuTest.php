<?php

declare(strict_types=1);

namespace Tests;

use App\Menu;
use PHPUnit\Framework\TestCase;

final class MenuTest extends TestCase
{
    public function testWithTip(): void
    {
        self::assertSame([6, 8], Menu::withTip([5, 7], 1));
    }

    public function testCheap(): void
    {
        self::assertSame([4, 9], Menu::cheap([4, 30, 9]));
    }

    public function testFirst(): void
    {
        self::assertSame(2, Menu::first(new \ArrayObject([3, 4])));
    }

    public function testDoubled(): void
    {
        self::assertSame([4, 6], Menu::doubled(...[2, 3]));
    }
}
