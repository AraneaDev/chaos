<?php

declare(strict_types=1);

namespace Tests;

use App\Archive;
use PHPUnit\Framework\TestCase;

final class ArchiveTest extends TestCase
{
    public function testReads(): void
    {
        self::assertSame('text of 4', (new Archive())->read('4'));
    }

    public function testNoPage(): void
    {
        $archive = new Archive();

        self::assertSame('', $archive->read(''));
        self::assertContains('no page', $archive->log);
    }
}
