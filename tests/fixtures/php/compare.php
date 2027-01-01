<?php

// Reads the snippets from a file. Runs each version of each one in a process of its own and
// compares what they did.

function run(string $source, int $mutant): array
{
    static $count = 0;
    $folder = __DIR__ . '/run' . ++$count;
    mkdir($folder);
    file_put_contents("$folder/a.php", $source);
    $settings = ['max_execution_time=1', 'memory_limit=64M', 'display_errors=stderr', 'log_errors=0',
        'zend.assertions=1', 'error_reporting=-1'];
    $command = [PHP_BINARY, '-n'];
    foreach ($settings as $setting) {
        array_push($command, '-d', $setting);
    }
    array_push($command, __DIR__ . '/run.php', "$folder/a.php");
    $process = proc_open($command, [1 => ['pipe', 'w']], $pipes, null, ['CHAOS_MUTANT' => $mutant]);
    $said = stream_get_contents($pipes[1]);
    proc_close($process);
    unlink("$folder/a.php");
    rmdir($folder);
    $lines = explode("\n", $said);

    return json_decode(end($lines), true) ?? ['end' => "nothing: $said", 'log' => [], 'out' => '',
        'reached' => [], 'tokens' => []];
}

$count = $wrong = 0;
$tell = function (string $what) use (&$wrong): void {
    $wrong++;
    echo $what, "\n";
};
foreach (json_decode(file_get_contents(__DIR__ . '/cases.json'), true) as $case) {
    if ($case['before_8_6'] && PHP_VERSION_ID >= 80600) {
        continue;
    }
    $with_lines = fn (array $run): string => implode("\n    ", [$run['end'], $run['out'], ...$run['log']]);
    $without = fn (array $run): string => preg_replace('/ @\d+/', '', $with_lines($run));
    $text = $case['lines'] ? $with_lines : $without;
    $original = run($case['source'], 0);
    if (!$case['throws'] && !str_starts_with($original['end'], 'value')) {
        $tell("{$case['name']}: the snippet itself ends with {$original['end']}");
    }
    $off = run($case['switched'], 0);
    // Without a switch that is on, the lines have to be the same as well.
    $same = $with_lines($original) === $with_lines($off);
    if ($without($original) !== $without($off) || (!$same && !$case['other_lines'])) {
        $tell("{$case['name']}: with every switch off\n  {$with_lines($original)}\n  {$with_lines($off)}");
    }
    if ($same && $case['other_lines']) {
        $tell("{$case['name']}: it has the lines of the original, so it is no exception");
    }
    if ($off['tokens'] !== ['tok']) {
        $tell("{$case['name']}: the file did not say that it was loaded");
    }
    foreach ($case['mutants'] as ['id' => $id, 'changed' => $changed, 'what' => $what]) {
        $count++;
        $hand = run($changed, 0);
        $on = run($case['switched'], $id);
        if ($text($hand) !== $text($on)) {
            $tell("{$case['name']}: $what\n  {$text($hand)}\n  {$text($on)}");
        }
        if ($text($hand) !== $text($original)) {
            foreach (['off' => $off, 'on' => $on] as $state => $run) {
                if (!in_array($id, $run['reached'], true) && $run['end'] !== 'no end') {
                    $tell("{$case['name']}: $what is not noted when it is $state");
                }
            }
        }
    }
}
echo json_encode(['count' => $count, 'wrong' => $wrong]), "\n";
