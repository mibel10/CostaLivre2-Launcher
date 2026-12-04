# Costa Livre 2 Launcher

Central nativa para Windows x64 feita em **Rust + Slint**. O launcher não precisa de navegador embutido, WebView2 ou Unity para iniciar. A interface usa ilustração vetorial própria inspirada na orla de Santa Luz.

## O que já faz

- Abas **Início**, **Novidades**, **Amigos**, **Downloads** e **Configurações**.
- Consulta automaticamente ao abrir e a cada 10 minutos enquanto está aberto. O botão **Buscar update** faz uma consulta manual.
- Instala, atualiza e abre a build Windows. Atualização automática é opcional; a primeira instalação sempre exige clicar em **Instalar**. Uma versão mais antiga só entra por ação explícita de voltar.
- Mostra progresso, cancela transferências, pode reinstalar a release disponível e volta para a instalação anterior. Baixa o ZIP completo, não usa atualizações diferenciais e não retoma um download interrompido.
- Instala em `%LOCALAPPDATA%\CostaLivre2Launcher`. Cada instalação usa uma pasta diferente e só se torna ativa depois da verificação e extração. Não move nem altera os saves do Unity, nem apaga as versões anteriores automaticamente.
- **Amigos** explica que a integração real com a Unity ainda não foi ligada. Não cria perfis ou status fictícios. A V1 atualiza o jogo, não o próprio launcher.

## Compilar e conseguir o executável

No Windows, instale Rust stable com o alvo MSVC e os Build Tools de C++ da Microsoft, então rode:

```powershell
cargo test --no-default-features --locked
cargo run --locked -- --check-release
cargo build --release --locked
```

O executável fica em `target/release/costa-livre-launcher.exe`. O workflow **Build launcher Windows** compila e publica um ZIP portátil como artefato de Actions no repo do launcher. A build comum verifica os pacotes pelo SHA-256 publicado pelo GitHub; abaixo está o modo com assinatura própria da equipe.

## Publicar a primeira build jogável no launcher

1. Abra [mibel10/CostaLivre2-Downloads → Releases](https://github.com/mibel10/CostaLivre2-Downloads/releases).
2. Anexe **um** ZIP de Windows x64 à release, por exemplo `CostaLivre2-Windows-x64.zip`. Ele precisa conter `Costa Livre 2.exe` (ou `CostaLivre2.exe`), `UnityPlayer.dll` e a pasta `_Data` correspondente; uma pasta externa no ZIP é aceita. Inclua também as demais DLLs e arquivos que a Unity gerou.
3. Publique a release. **Rascunho não aparece para jogadores**. Se marcada como pré-release, habilite **Incluir versões beta já publicadas** no launcher.
4. Atualize a consulta no launcher. Sem ZIP compatível, o app mostra que não há release Windows e não substitui uma versão instalada.

O launcher só instala arquivos do repositório oficial de downloads e exige o digest SHA-256 fornecido pela API do GitHub. Não guarda token do GitHub nem consulta o repositório privado do jogo. A publicação no repositório de downloads continua separada deste workflow.

## Modo assinado para distribuição

Para exigir assinatura da equipe além do SHA-256 do GitHub, configure a variável **pública** de build `CL2_RELEASE_PUBLIC_KEY` (32 bytes Ed25519 em hex). Se a chave for definida, todas as releases precisam carregar:

- `windows-update.json` com os campos exatos `release` (tag), `filename` (nome do ZIP), `bytes` e `sha256` (64 dígitos hex sem prefixo).
- `windows-update.sig` com a assinatura Ed25519 dos bytes exatos de `windows-update.json`, em hex.

Mantenha a chave privada apenas no ambiente de assinatura e não a inclua no repositório nem no launcher. Com o modo assinado ativo, ausência de manifesto, assinatura inválida ou digest divergente impede a instalação.

Feito com [Slint](https://slint.dev/). Consulte as licenças das dependências antes de redistribuir o binário.
