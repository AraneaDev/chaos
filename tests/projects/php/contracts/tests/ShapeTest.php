<?php

declare(strict_types=1);

namespace Tests;

use App\Shape;
use App\Square;
use PHPUnit\Framework\TestCase;

final class ShapeTest extends TestCase
{
    public function testASquare(): void
    {
        $square = new Square(5);

        self::assertSame(20, $square->around());
        self::assertFalse($square->isSimplest());
    }

    public function testATriangle(): void
    {
        $triangle = new class () extends Shape {
            public function sides(): int
            {
                return 3;
            }

            protected function side(): int
            {
                return 1;
            }
        };

        self::assertTrue($triangle->isSimplest());
    }
}
