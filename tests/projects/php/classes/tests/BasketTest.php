<?php

declare(strict_types=1);

namespace Tests;

use App\Basket;
use PHPUnit\Framework\TestCase;

final class BasketTest extends TestCase
{
    private Basket $basket;

    protected function setUp(): void
    {
        $this->basket = new Basket();
    }

    public function testStartsEmpty(): void
    {
        self::assertTrue($this->basket->isEmpty());
    }

    public function testAddsUp(): void
    {
        $this->basket->add('pear', 2)->add('plum', 3)->add('pear', 4);

        self::assertSame(9, $this->basket->count());
    }

    public function testAddsOneByItself(): void
    {
        $this->basket->add('fig');

        self::assertGreaterThan(0, $this->basket->count());
    }
}
