<?php

declare(strict_types=1);

namespace Tests;

use App\Label;
use PHPUnit\Framework\TestCase;

final class LabelTest extends TestCase
{
    public function testOf(): void
    {
        self::assertStringContainsString('Ann', Label::of('Ann'));
        self::assertStringEndsWith('Ann!', Label::of('Ann', '!'));
    }
}
