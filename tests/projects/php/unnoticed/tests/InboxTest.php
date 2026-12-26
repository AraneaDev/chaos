<?php

declare(strict_types=1);

namespace Tests;

use App\Inbox;
use PHPUnit\Framework\TestCase;

final class InboxTest extends TestCase
{
    public function testALetterWithANumberForAName(): void
    {
        self::assertSame('unknown', Inbox::sender(['from' => 12]));
    }

    public function testALetterWithAName(): void
    {
        self::assertNotEmpty(Inbox::sender(['from' => 'eve']));
    }

    public function testAnOddNumberOfPages(): void
    {
        self::assertSame(1, Inbox::sheets(5));
    }
}
