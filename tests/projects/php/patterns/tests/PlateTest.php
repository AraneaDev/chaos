<?php

declare(strict_types=1);

namespace Tests;

use App\Plate;
use PHPUnit\Framework\TestCase;

final class PlateTest extends TestCase
{
    public function testValid(): void
    {
        self::assertTrue(Plate::isValid('AB123'));
    }

    public function testInvalid(): void
    {
        self::assertFalse(Plate::isValid('xAB1'));
        self::assertFalse(Plate::isValid('AB'));
    }
}
