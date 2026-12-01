$ErrorActionPreference = "Stop"

$rawDir = Join-Path (Get-Location) "dev-data\raw"
New-Item -ItemType Directory -Force -Path $rawDir | Out-Null

$csvPath = Join-Path $rawDir "sample_companies.csv"
$pscPath = Join-Path $rawDir "sample_psc.ndjson"
$utf8NoBom = [System.Text.UTF8Encoding]::new($false)

# 1. Build 1,000 synthetic companies
$csvLines = [System.Collections.Generic.List[string]]::new()
$csvLines.Add("CompanyName,CompanyNumber,RegAddress.AddressLine1,RegAddress.PostCode,CompanyStatus,IncorporationDate,DissolutionDate,SICCode.SicText_1")

for ($i = 1; $i -le 1000; $i++) {
    $num = $i.ToString("D8")
    $name = "MORNOOM TEST CO $i LTD"
    $addr1 = "$i Prince of Wales Road"
    $pc = "NR1 1PT"
    $status = "Active"
    $inc = "15/03/2020"
    $dis = ""
    $sic = "62020 - Information technology consultancy activities"

    switch ($i) {
        38 {
            $name = "PHOENIX ANCESTOR ALPHA LTD"
            $addr1 = "10 Castle Meadow"
            $pc = "NR1 3AA"
            $status = "Liquidation"
            $inc = "10/01/2014"
            $dis = "01/12/2016"
        }
        39 {
            $name = "PHOENIX BRIDGE ONE LTD"
            $addr1 = "12 Castle Meadow"
            $pc = "NR1 3AB"
            $status = "Dissolved"
            $inc = "12/01/2015"
            $dis = "15/11/2018"
        }
        40 {
            $name = "PHOENIX BRIDGE TWO LTD"
            $addr1 = "14 Castle Meadow"
            $pc = "NR1 3AC"
            $status = "Active"
            $inc = "01/03/2017"
        }
        41 {
            $name = "PHOENIX HOLDING THREE LTD"
            $addr1 = "16 Castle Meadow"
            $pc = "NR1 3AD"
            $status = "Active"
            $inc = "01/02/2019"
        }
        42 {
            $name = "MORNOOM TEST CO 42 LTD"
            $addr1 = "18 Castle Meadow"
            $pc = "NR1 3AE"
            $status = "Active"
            $inc = "10/01/2021"
        }
        43 {
            $name = "DISTRESSED SUPPLIER HOLDINGS LTD"
            $addr1 = "1 Virtual Office Way"
            $pc = "EC2A 1NT"
            $status = "In Liquidation"
            $inc = "05/06/2018"
        }
        44 {
            $name = "INTERMEDIATE SPV 44 LTD"
            $addr1 = "1 Virtual Office Way"
            $pc = "EC2A 1NT"
            $status = "Active"
            $inc = "01/05/2022"
        }
        default {
            if ($i -ge 400) {
                # 600+ companies at one address to trigger FLAG_SUPERNODE
                $addr1 = "1 Virtual Office Way"
                $pc = "EC2A 1NT"
                $sic = "70100 - Activities of head offices"
            } elseif (($i % 25) -eq 0) {
                $status = "Liquidation"
                $inc = "01/04/2017"
                $dis = "01/09/2023"
            }
        }
    }

    $csvLines.Add("`"$name`",`"$num`",`"$addr1`",`"$pc`",`"$status`",`"$inc`",`"$dis`",`"$sic`"")
}

[System.IO.File]::WriteAllLines($csvPath, $csvLines, $utf8NoBom)

# 2. Build PSC NDJSON (corporate chains + individual PSCs with ECCTA IDV states)
$pscLines = [System.Collections.Generic.List[string]]::new()

function Add-CorpPsc {
    param(
        [string]$CompanyNumber,
        [string]$ParentNumber,
        [string]$NotifiedOn,
        [string]$CeasedOn = $null
    )
    $data = [ordered]@{
        kind           = "corporate-entity-person-with-significant-control"
        name           = "CORPORATE PSC $ParentNumber"
        notified_on    = $NotifiedOn
        identification = @{ registration_number = $ParentNumber }
        links          = @{ self = "/company/$CompanyNumber/persons-with-significant-control/corporate-entity/corp-$ParentNumber" }
    }
    if ($CeasedOn) { $data["ceased_on"] = $CeasedOn }

    $row = [ordered]@{
        company_number = $CompanyNumber
        data           = $data
    }
    $pscLines.Add(($row | ConvertTo-Json -Compress -Depth 6))
}

function Add-IndivPsc {
    param(
        [string]$CompanyNumber,
        [string]$Name,
        [int]$DobYear,
        [int]$DobMonth,
        [string]$Nationality,
        [string]$NotifiedOn,
        [string]$CeasedOn = $null,
        [string]$IdvVerifiedOn = $null,
        [string]$IdvEndedOn = $null
    )
    $slug = ($Name -replace "[^A-Za-z0-9]", "").ToLowerInvariant()
    $data = [ordered]@{
        kind          = "individual-person-with-significant-control"
        name          = $Name
        nationality   = $Nationality
        notified_on   = $NotifiedOn
        date_of_birth = @{ year = $DobYear; month = $DobMonth }
        links         = @{ self = "/company/$CompanyNumber/persons-with-significant-control/individual/$slug" }
    }
    if ($CeasedOn) { $data["ceased_on"] = $CeasedOn }
    if ($IdvVerifiedOn -or $IdvEndedOn) {
        $idv = [ordered]@{}
        if ($IdvVerifiedOn) { $idv["identity_verified_on"] = $IdvVerifiedOn }
        if ($IdvEndedOn) { $idv["appointment_verification_end_on"] = $IdvEndedOn }
        $data["identity_verification_details"] = $idv
    }

    $row = [ordered]@{
        company_number = $CompanyNumber
        data           = $data
    }
    $pscLines.Add(($row | ConvertTo-Json -Compress -Depth 6))
}

# Planted 4-hop Phoenix Chain: 00000038 -> 00000039 -> 00000040 -> 00000041 -> 00000042
Add-CorpPsc -CompanyNumber "00000039" -ParentNumber "00000038" -NotifiedOn "2015-01-15" -CeasedOn "2016-12-01"
Add-CorpPsc -CompanyNumber "00000040" -ParentNumber "00000039" -NotifiedOn "2017-03-01" -CeasedOn "2018-11-30"
Add-CorpPsc -CompanyNumber "00000041" -ParentNumber "00000040" -NotifiedOn "2019-02-01" -CeasedOn "2020-10-15"
Add-CorpPsc -CompanyNumber "00000042" -ParentNumber "00000041" -NotifiedOn "2021-01-10"

# Planted 2-hop Insolvency Contributor: 00000043 -> 00000044 -> 00000042
Add-CorpPsc -CompanyNumber "00000044" -ParentNumber "00000043" -NotifiedOn "2022-05-01"
Add-CorpPsc -CompanyNumber "00000042" -ParentNumber "00000044" -NotifiedOn "2023-06-01"

# Planted Individual PSCs with ECCTA IDV states
Add-IndivPsc -CompanyNumber "00000042" -Name "Eleanor Vance" -DobYear 1978 -DobMonth 4 -Nationality "British" -NotifiedOn "2021-01-10" -IdvVerifiedOn "2025-11-12"
Add-IndivPsc -CompanyNumber "00000041" -Name "Eleanor Vance" -DobYear 1978 -DobMonth 4 -Nationality "British" -NotifiedOn "2019-02-01" -IdvVerifiedOn "2025-11-12"
Add-IndivPsc -CompanyNumber "00000042" -Name "Marcus Thorne" -DobYear 1971 -DobMonth 9 -Nationality "British" -NotifiedOn "2022-03-01" -IdvVerifiedOn "2025-06-01" -IdvEndedOn "2026-04-01"
Add-IndivPsc -CompanyNumber "00000038" -Name "Marcus Thorne" -DobYear 1971 -DobMonth 9 -Nationality "British" -NotifiedOn "2014-01-10" -CeasedOn "2016-12-01"
Add-IndivPsc -CompanyNumber "00000044" -Name "Viktor Kovalenko" -DobYear 1983 -DobMonth 11 -Nationality "Cypriot" -NotifiedOn "2022-05-01"

# Background corporate links from every insolvent company (multiples of 25) to give search results varied PPR scores
for ($i = 50; $i -le 375; $i += 25) {
    $parent = $i.ToString("D8")
    $child1 = ($i + 1).ToString("D8")
    $child2 = ($i + 2).ToString("D8")
    Add-CorpPsc -CompanyNumber $child1 -ParentNumber $parent -NotifiedOn "2021-04-01"
    Add-CorpPsc -CompanyNumber $child2 -ParentNumber $child1 -NotifiedOn "2023-01-15"
}

[System.IO.File]::WriteAllLines($pscPath, $pscLines, $utf8NoBom)

Write-Host "Generated $($csvLines.Count - 1) companies -> $csvPath"
Write-Host "Generated $($pscLines.Count) PSC records -> $pscPath"