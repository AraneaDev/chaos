<?php

declare(strict_types=1);

namespace Tests;

use App\Alarm;
use App\Siren;
use PHPUnit\Framework\TestCase;

final class AlarmTest extends TestCase
{
    public function testFire(): void
    {
        $siren = $this->createMock(Siren::class);
        $siren->expects($this->once())->method('sound')->with(3);

        self::assertTrue((new Alarm($siren))->check(90));
    }

    public function testNoFire(): void
    {
        $siren = $this->createMock(Siren::class);
        $siren->expects($this->never())->method('sound');

        self::assertFalse((new Alarm($siren))->check(20));
    }
}
