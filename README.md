# Costa Livre 2 Launcher

Central nativa para Windows e Linux x64 feita em **Rust + Slint**. O launcher não precisa de navegador embutido, WebView2 ou Unity para iniciar. A tela inicial tem um painel escuro sem imagens, atalhos de instalação e diagnóstico, amigos e um botão de ação fixo no rodapé. Miniplayer, Modo sofá e Estúdio oferecem os recursos de arte; as capas incorporadas são ilustrativas, não capturas do jogo.

## O que já faz

- Abas **Jogo**, **Notícias**, **Amigos**, **Versões**, **Opções**, **Suporte** e **Ferramentas**.
- Consulta o jogo e o launcher em segundo plano ao abrir, exceto no modo offline. Quando há versões mais novas disponíveis, o aviso inicial distingue **Jogo** de **Launcher**. Fechar o aviso mantém disponíveis as ações de atualização já existentes. Enquanto a janela está aberta, o catálogo do jogo é revisto periodicamente. O botão **Buscar atualização** faz uma consulta manual.
- Instala, atualiza e abre o mesmo ZIP Windows do jogo nos dois sistemas. No Linux, o launcher continua nativo e abre o jogo via Proton (com `umu-run`) ou Wine. Atualização automática é opcional; a primeira instalação sempre exige clicar em **Instalar**. Uma versão mais antiga só entra por ação explícita de voltar.
- Quando só há uma beta compatível, **Opções de beta** abre a seção certa. Você escolhe se quer ativar o canal. O launcher não aceita betas nem inicia a primeira instalação sozinho.
- Ao baixar uma instalação ou atualização do jogo, use **Pausar**. **Retomar** reabre a confirmação com o espaço necessário e o tamanho já guardado em cache. A pausa da mesma versão e do mesmo arquivo sobrevive a uma nova consulta e à reabertura do launcher, mesmo com atualização automática. Uma release diferente segue a preferência do canal. O servidor ainda pode exigir reinício do download. Em verificação, extração, importação ou reparo a ação continua sendo **Cancelar** até o início da aplicação.
- Mostra progresso, cancela transferências, pode reinstalar a release disponível e volta para a instalação anterior. Retoma downloads interrompidos do mesmo pacote, inclusive após reabrir o launcher; o Estúdio permite ativar atualizações diferenciais quando há índice de blocos.
- Instala em `%LOCALAPPDATA%\CostaLivre2Launcher` no Windows e `$XDG_DATA_HOME/costa-livre-2-launcher` no Linux (normalmente `~/.local/share/costa-livre-2-launcher`). Cada instalação usa uma pasta diferente e só se torna ativa depois da verificação e extração. Não move nem altera os saves do Unity, nem apaga as versões anteriores automaticamente.
- **Amigos** mostra a lista e a presença reais do Unity Friends usando uma build compatível do jogo. Em uma sessão compatível aberta pelo launcher também permite editar presença e gerenciar convites de sala.

## Baixar para Android ou Xbox pelo PC

Em **Versões → Outros aparelhos**, **Baixar APK Android** abre o APK oficial estável no navegador, ou abre a página da prévia se não houver pacote estável. Transfira o arquivo ao aparelho Android e abra para instalar. **Abrir pacote Xbox** abre a release com APPX do jogo, dando preferência a uma versão estável; baixe o pacote e use o Xbox Device Portal no console em Dev Mode. Caso a release disponibilize dependências, mantenha-as da mesma versão. Não é instalação automática, não altera o jogo do PC e não garante que Android/Xbox tenham a mesma versão do PC. Artefatos temporários do GitHub Actions não entram no catálogo. Os botões não consultam a rede no modo offline. Se a consulta automática falhar, **Ver versões oficiais** abre o catálogo no navegador. Ativar o modo offline descarta consultas ainda em andamento e não abre uma aba atrasada.

Em **Versões → Pacote HD opcional**, **Baixar Pacote HD · 118 MB** instala só as texturas, sem baixar o jogo de novo. Feche o jogo; reserve cerca de 253 MB livres durante a instalação. Você pode acompanhar e cancelar o download, e o launcher confere tamanho e integridade antes de ativar os arquivos. Na build compatível do jogo (a #111 não é), ligue o pacote em **Opções → Gráficos → Ajustes avançados → Pacote HD**, com preset Médio ou superior e Texturas no Alto. Super Batata não carrega os mapas. O launcher leva o pacote gerenciado a uma versão nova quando há espaço; se não der, a versão anterior conserva o HD e você pode baixar novamente. O modo offline continua sem tráfego automático.


## Meu PC roda?

A verificação distingue RAM total da memória disponível no momento. A recomendação muda se o PC tem pouca RAM, se outros apps estão ocupando a memória ou se ela não pôde ser medida. **Usar perfil Leve** é reversível e vale na próxima abertura do jogo. **Testar vídeo** informa se o quadro Direct3D 11 foi renderizado por software; isso é separado do diagnóstico de desempenho, que só pode ser confirmado rodando o jogo.

## Radar, modo leve e recuperação

- Em **Notícias**, o Radar do Patch mostra o tamanho do pacote para seu sistema e as notas da release oficial. Para categorizar as mudanças, use cabeçalhos Markdown `## Cidades` e `## Missões` com listas. Quando elas não aparecem nas notas, o Radar informa que não há detalhes, sem presumir que nada mudou.
- Em **Opções → Jogo**, o **Modo leve** solicita uma janela de 960 × 540 ao abrir o jogo, sem escrever nos saves. Ajustes internos de gráficos dependem de uma build do jogo compatível com a opção do launcher.
- Após uma falha detectada ao abrir (ou um encerramento com código de erro), **Recuperar** abre **Versões** se houver versão anterior. A restauração exige confirmação, copia o progresso transacional conhecido (incluindo o diário de contratos) e pausa o auto-update. Estado legado que só existe no registro/PlayerPrefs do sistema, credenciais e dados em nuvem não são copiados. A versão anterior pode não ler saves mais novos; não há restauração automática.
- Opcionalmente, baixe a atualização em segundo plano enquanto joga a versão instalada. O pacote é validado e preparado em uma pasta separada; a troca só ocorre quando o jogo fecha. Fechar o launcher cancela a operação com segurança e preserva o parcial para uma nova tentativa. Escolha entre sem limite, 2, 5 ou 10 MiB/s antes de iniciar o download.

## Temas, controle, alertas e suporte

- Em **Configurações → Visual**, escolha a capa do Miniplayer e do Modo sofá, entre **Santa Luz**, **Calado** ou **Antutu City**. O launcher salva a escolha.
- Controle: **LB/RB** trocam de aba; **↑/↓** escolhem uma ação; **←/→** rolam painéis; **A** confirma; **B** volta. Em **Opções**, confirme a aba destacada para percorrer suas seis seções. Em diálogos, use também Tab, Shift+Tab, Enter e Esc. As dicas aparecem na barra inferior. Teclado e mouse continuam disponíveis; o launcher ignora o controle enquanto está fora de foco.
- Em **Opções → Convites**, ative **Avisar quando um amigo enviar um convite** se quiser pop-ups. O launcher só recebe convites reais quando o jogo e o launcher estão abertos e conectados a Amigos. O contador interno continua funcionando se as notificações do sistema estiverem desabilitadas. A primeira sincronização é usada como referência, não como convite novo.
- **Suporte → Reportar bug** gera um rascunho editável com a versão do launcher, versão do jogo, sistema e última etapa com erro. O modelo não inclui logs, caminhos, nomes de usuário, áudio, chaves nem tokens. Você pode copiar, salvar localmente e, se tiver acesso ao repositório, abrir o formulário do GitHub e postar manualmente. O launcher não envia o texto.

## Sincronizar amigos

1. Instale uma build do Costa Livre 2 que inclua o protocolo local `cl2-friends-v1`.
2. Abra o jogo pelo launcher e acesse **Online → Amigos**, aguardando a conexão com Unity Friends.
3. Na aba **Amigos** do launcher, clique em **Sincronizar**. O sufixo da conta corresponde ao ID mostrado no jogo. O launcher mostra os contatos reais e atualiza automaticamente a aba enquanto o jogo aberto por ele estiver rodando.
4. Depois da primeira sincronização bem-sucedida naquela instalação, **Sincronizar** também pode consultar explicitamente um modo discreto do mesmo executável com o jogo fechado. Uma versão antiga nunca é iniciada nesse modo. Com Proton/Wine, sincronize com o jogo aberto; não é iniciada uma segunda sessão em segundo plano.

O jogo continua sendo o único a autenticar no Unity. O launcher não lê tokens do Unity, não cria outro usuário e não publica presença por conta própria. Abrir o jogo fora do launcher, fechá-lo, perder a sessão ou usar uma versão sem o canal de ações limita a aba à consulta. Fechar o launcher não desconecta o jogo.

- **Minha presença:** escolha Automático, Online, Ausente, Ocupado ou Invisível e aplique. A escolha vale para a sessão atual. Apenas Automático publica a atividade do jogo; Invisível aparece offline. A indicação pendente distingue a solicitação da confirmação pelo Unity Friends.
- **Convidar:** entre numa sala MPS com vaga, sincronize e selecione um amigo. A seleção não envia nada: clique em **Convidar** para transmitir. O envio ao Friends não garante que o cliente remoto recebeu. A retirada envia uma mensagem de cancelamento a clientes compatíveis, não revoga o código no Relay e não desconecta quem já entrou.
- **Receber:** no menu Online do jogo, fora de uma sala e com o nome escolhido, use **Entrar**. O jogo valida o convite novamente e abre o fluxo normal de conexão, inclusive a solicitação de senha quando aplicável. **Recusar** remove o convite localmente; não publica sua decisão ao remetente.
- O canal de ações usa uma chave aleatória por processo, identificadores opacos vinculados à conta e à sala, autenticação HMAC, prazos curtos e deduplicação local. O código da sala e as credenciais Unity não trafegam nesses pedidos. Não é uma defesa contra outro processo que já controle a mesma conta do sistema operacional. Não fornece revogação central nem uso único no servidor.

O vínculo permanente no jogo usa **Unity Player Accounts**, preservando o PlayerId anterior. Ele depende de habilitar o provedor, cadastrar Windows e preencher o Client ID no projeto Unity. A lista no mesmo PC também pode ser consultada com a sessão já existente, sem o vínculo permanente.

## Compilar e conseguir o executável

No Windows, instale Rust stable com o alvo MSVC e os Build Tools de C++ da Microsoft, então rode:

```powershell
cargo test --no-default-features --locked
cargo run --locked -- --check-release
cargo build --release --locked
```

O executável fica em `target/release/costa-livre-launcher.exe`. O workflow **Build launcher Windows** compila e publica um ZIP portátil como artefato de Actions no repo do launcher. A build comum verifica os pacotes pelo SHA-256 publicado pelo GitHub; abaixo está o modo com assinatura própria da equipe.

No Linux x64, usando Ubuntu 24.04 ou compatível:

```bash
sudo apt install pkg-config libfontconfig1-dev libxkbcommon-dev libudev-dev
cargo test --no-default-features --locked
cargo build --release --locked
./target/release/costa-livre-launcher --check-release
```

O workflow **Build launcher Linux** gera um TAR.GZ portátil x64. Extraia-o e execute `./CostaLivre2-Launcher` em uma sessão gráfica. O artefato CI tem ambiente-base Ubuntu 24.04; versões anteriores de glibc e outras distribuições não tiveram compatibilidade verificada.

A marca e uma linha de luz destacam a abertura da tela inicial. A abertura não bloqueia Jogar nem espera o GitHub. Em **Opções → Visual**, **Reduzir animações do launcher** desativa a abertura e as transições.

**Modo leve do launcher** é separado dos gráficos do jogo: mantém o cenário estático, reduz efeitos, espaça a verificação do disco e adia a consulta automática de versões enquanto o jogo está aberto. Consulta manual, convites e manutenção continuam disponíveis.

Em **Opções → Som**, controle o volume só da interface, escute os três sinais antes de escolher e use **Modo noturno** para silenciar todos. Os sinais de início do jogo e instalação concluída são distintos; no Linux, precisam de pelo menos um player suportado pelo launcher.

### Testar instalação e rollback pela interface

Com Python 3.10+ e a cadeia de compilação de desktop, rode na raiz do repositório:

```sh
python3 tests/launcher_journey.py
```

No Windows, use `py -3` em vez de `python3`. O teste compila o binário de testes com `--locked` e abre quatro processos do launcher em uma biblioteca temporária. A interface Slint é desenhada em memória. O teste usa cliques e ações do controle para conferir adesão à beta, duas pausas, retomadas com `Range` e `If-Range`, verificação completa, atualização automática e restauração confirmada. Acrescente `--captures pasta-nova` para guardar as telas em PPM.

Por padrão o servidor HTTP local oferece ZIPs pequenos, sem código executável. Para repetir com os dois pacotes Windows históricos, guarde os seguintes downloads como indicado e use `python3 tests/launcher_journey.py --packages pasta-dos-zips`. O script confere tamanho e SHA-256 fixados antes do teste. Reserve 1 GiB livre no volume temporário, além dos ZIPs e da compilação.

- [v0.3.6](https://github.com/mibel10/CostaLivre2-Downloads/releases/download/v0.3.6/CostaLivre2Windows.zip) → `v0.3.6-CostaLivre2Windows.zip`
- [build-2026-12-13](https://github.com/mibel10/CostaLivre2-Downloads/releases/download/build-2026-12-13/CostaLivre2Windows.zip) → `build-2026-12-13-CostaLivre2Windows.zip`

A substituição do catálogo existe apenas em `cfg(test)`. O ensaio não consulta o GitHub em tempo real, não testa o Setup nem a atualização do próprio launcher e **não executa o jogo**. No Linux confere as mensagens de Wine e umu-run ausentes em um PATH isolado. A abertura do jogo e o primeiro quadro da Unity ainda exigem um ambiente com o runtime e o vídeo funcionando.

## Jogar no Linux

Instale **Proton via [umu-launcher](https://github.com/Open-Wine-Components/umu-launcher)** (com `umu-run` no PATH) ou **Wine** (com `wine` ou `wine64` no PATH). Clique em **Instalar** e depois **Jogar**. Na primeira abertura, o launcher prefere Proton se detectar `umu-run`; caso contrário, usa Wine. O Proton pode baixar o próprio runtime na primeira abertura. O launcher não instala Wine nem altera o prefixo global. Por padrão, mantém o prefixo existente; em Ferramentas, você pode selecionar outro runtime explicitamente.

O perfil fica em `proton-prefix` ou `wine-prefix` dentro da pasta do launcher e não é substituído quando o jogo atualiza. Builds Linux antigas já instaladas ainda abrem direto. A primeira troca de uma instalação Linux nativa para a edição Windows exige clicar em **Atualizar**, mesmo com atualização automática ligada. Essa troca preserva os saves Linux antigos no perfil original, mas **não os importa** para o perfil Windows.

### Meu PC roda?

Na aba **Jogo**, abra **Meu PC roda?** antes de baixar o jogo. A tela começa
a verificar o PC sem travar a interface e mostra primeiro o que testar ou
o que impede o teste. Para PC fraco, **Usar perfil Leve** grava apenas a
preferência de abertura do jogo; a mudança vale na próxima abertura e pode
ser revertida em **Opções → Jogo**. Nenhum teste altera automaticamente
o perfil escolhido.

A verificação consulta espaço na biblioteca e, no Linux, lista a GPU/driver pelo DRM,
adaptadores Vulkan quando `vulkaninfo` estiver instalado e o runtime que seria
usado (Wine ou Proton/umu). Se a consulta Vulkan não estiver disponível, isso
não é tratado como incompatibilidade.

No Windows, a leitura mostra a build do SO, arquitetura, CPU, RAM e adaptadores
DXGI. A memória compartilhável não é VRAM dedicada. Em drivers antigos, a
versão da UMD D3D9 pode não coincidir com a do pacote. O D3D12 é consultado
por adaptador com D3D12CreateDevice sem criar o dispositivo: aceitar um feature
level não confirma um quadro nem a compatibilidade do jogo. O Vulkan usa
vulkaninfo.exe apenas quando instalado na pasta de sistema. Falha ou timeout na
consulta significa **não verificado**, não incompatibilidade.

**Testar vídeo** abre uma janela temporária e tenta apresentar um quadro via D3D11.
No Windows também testa um contexto OpenGL/WGL isolado, sem inferir a versão
máxima do driver a partir do contexto criado.
No Linux, o teste usa um prefixo temporário separado: não toca em saves nem no
prefixo do jogo. O umu pode baixar seus próprios componentes se necessário,
por isso o teste Proton não roda no modo offline. Ver um quadro é uma prova
do caminho básico de vídeo, não uma confirmação de gameplay ou FPS. O código
do executável de teste fica em `tools/pc-check/`.

### Quando o jogo não abrir

Se o processo fechar logo no início ou continuar sem uma janela confirmada, abra **Diagnóstico de abertura** no launcher. **Abrir log desta tentativa** abre o `Player.log` local, se a Unity chegou a gravá-lo; o launcher não exibe um log antigo nem o envia automaticamente. Se nem o runtime conseguiu iniciar a Unity, pode não existir log do jogo.

No Linux, com o jogo fechado e outro runtime disponível (`wine`/`wine64` ou `umu-run` para Proton), **Selecionar e testar** troca para ele e abre a instalação existente. Seus saves continuam separados por perfil. O launcher não reinstala o jogo nem tenta outro runtime enquanto o perfil está em uso.

### Instalar Wine

Na aba **Jogo**, a biblioteca sinaliza a ausência de Wine ou do umu-run após verificar a instalação. A conferência dos arquivos não significa que o jogo abriu ou que apresentou um quadro.
Se você tentar **Jogar** sem um runtime compatível, o launcher mostra **Instalar Wine** e abre as instruções dentro da aba **Jogo**. O botão **Documentação** do painel abre este guia no navegador, se você quiser. Ele não instala pacotes sozinho nem altera a instalação do jogo.

- No **CachyOS** ou **Arch Linux**, em um sistema atualizado, rode `sudo pacman -S wine` no terminal. Veja o [guia do CachyOS](https://wiki.cachyos.org/pt/configuration/gaming/#wine-cachyos).
- Em outras distribuições, procure por **Wine** no gerenciador de aplicativos ou instale o pacote pelo repositório oficial da sua distribuição.
- Depois de instalar, feche e reabra o launcher e clique **Jogar**. Não precisa baixar o jogo de novo. Steam e Proton não são obrigatórios se você instalou o Wine.
- Se você já jogava com Proton e falta o `umu-run`, o botão **Guia do Proton** mostra no launcher como restaurar o perfil existente e dá acesso à documentação do [umu-launcher](https://github.com/Open-Wine-Components/umu-launcher), preservando seu perfil anterior.

## Publicar a primeira build jogável no launcher

1. Abra [mibel10/CostaLivre2-Downloads → Releases](https://github.com/mibel10/CostaLivre2-Downloads/releases).
2. Anexe **um** ZIP de Windows x64 à release, por exemplo `CostaLivre2-Windows-x64.zip`. Ele precisa conter `Costa Livre 2.exe` (ou `CostaLivre2.exe`), `UnityPlayer.dll` e a pasta `_Data` correspondente; uma pasta externa no ZIP é aceita. Inclua também as demais DLLs e arquivos que a Unity gerou. A primeira beta também é reconhecida com o nome legado `CostaLivre2Windows.zip`.
3. Não precisa anexar um pacote Linux: o launcher atualizado escolhe o ZIP Windows nos dois sistemas. A build do launcher em si continua separada para cada sistema.
4. Publique a release. **Rascunho não aparece para jogadores**. Se marcada como pré-release, habilite **Opções → Versões → Receber versões beta do jogo** no launcher. Se faltarem pacotes para sua plataforma, o Radar do Patch explica e oferece o link direto da release.
5. Atualize a consulta no launcher. Sem pacote compatível, o app informa que não há release para o sistema atual e não substitui uma versão instalada.

O launcher só instala arquivos do repositório oficial de downloads e exige o digest SHA-256 fornecido pela API do GitHub. Não guarda token do GitHub nem consulta o repositório privado do jogo. A publicação no repositório de downloads continua separada deste workflow.

## Modo assinado para distribuição

Para exigir assinatura da equipe além do SHA-256 do GitHub, configure a variável **pública** de build `CL2_RELEASE_PUBLIC_KEY` (32 bytes Ed25519 em hex). Se a chave for definida, todas as releases precisam carregar:

- `windows-update.json` com os campos exatos `release` (tag), `filename` (nome do ZIP), `bytes` e `sha256` (64 dígitos hex sem prefixo).
- `windows-update.sig` com a assinatura Ed25519 dos bytes exatos de `windows-update.json`, em hex.

Os dois sistemas usam o manifesto Windows acima. Os arquivos `linux-update.json` e `linux-update.sig` só são necessários para reparar instalações Linux nativas antigas distribuídas com assinatura.

Mantenha a chave privada apenas no ambiente de assinatura e não a inclua no repositório nem no launcher. Com o modo assinado ativo, ausência de manifesto, assinatura inválida ou digest divergente impede a instalação.

Feito com [Slint](https://slint.dev/). Consulte as licenças das dependências antes de redistribuir o binário.

### Visual do launcher

A tela inicial usa a arte local da cidade e uma marca vetorial. A barra superior mantém as sete abas visíveis e prioriza as que você fixar em **Opções → Abas**. Em modo leve, os cabeçalhos dispensam a arte de fundo. O visual não exige efeito de blur, vídeo, dependências novas ou outra consulta de rede. Os testes de interface conferem navegação, instalação, atalhos e recuperação com a janela normal e compacta.

## Instalar e atualizar o próprio launcher

- **Windows x64:** rode `CostaLivre2-Launcher-Setup-x64.exe` (Inno Setup). Escolha a pasta; o atalho no menu Iniciar é criado e o atalho na área de trabalho é opcional. Para remover, use **Aplicativos instalados** do Windows. O desinstalador não apaga a pasta de dados do jogo.
- **Linux x64:** extraia o TAR.GZ para uma pasta pessoal, execute `CostaLivre2-Launcher` e, se quiser, use **Opções → Versões → Instalar neste PC**. A atualização não usa AppImage. Para migrar uma instalação antiga, use **Remover launcher do menu** na edição antiga antes de instalar a nativa no menu. Isso não remove dados do jogo. Em seguida extraia o pacote nativo.
- **Atualização do launcher:** consulte o canal estável ao abrir (exceto em modo offline). Ao pedir o download, o launcher verifica o manifesto Ed25519, confere SHA-256 e tamanho e só então prepara o pacote. Reiniciar para aplicar ainda exige jogo e operações fechados. No Linux, o launcher inicia o executável verificado em preparação. O caminho instalado só é trocado atomicamente depois que a nova versão confirma a abertura da interface. No Windows, a atualização silenciosa pelo launcher exige uma instalação registrada e sem elevação. O launcher limpa cópias temporárias do instalador após o reinício e nas próximas aberturas. O Setup guarda uma cópia do executável anterior e confere o SHA-256 antes da troca. Um supervisor exige que a versão nova confirme a abertura da interface em até 25 segundos. Se a inicialização falhar, o Setup tenta recolocar o executável anterior; se o arquivo estiver em uso, indica a cópia de recuperação. A reversão cobre o executável, não o histórico do instalador, arquivos auxiliares ou metadados do desinstalador. Uma queda de energia ou encerramento do próprio instalador pode exigir recuperação manual da cópia `.previous-<PID>`. Esse fluxo deve ser testado com o Setup assinado no Windows antes de publicar.
- O Setup pode provocar um aviso do SmartScreen se não tiver Authenticode. A assinatura de atualização do launcher não substitui Authenticode. Binários sem chave pública configurada não aplicam atualização pelo launcher; o download manual da release continua disponível.

### Preparar uma atualização assinada do launcher

1. Configure no build apenas a **chave pública** Ed25519 exclusiva do launcher: variável `CL2_LAUNCHER_UPDATE_PUBLIC_KEY`, representação hexadecimal dos 32 bytes brutos (64 caracteres). A chave privada não deve entrar no repositório nem ser necessária para compilar.
2. Aumente o número no Cargo, compile a release, e gere um manifesto ao lado de cada pacote: `<nome do pacote>.manifest.json`. Use exatamente os campos abaixo, com tamanho em bytes e SHA-256 real do pacote. Use `windows-x86_64` com `CostaLivre2-Launcher-Setup-x64.exe` ou `linux-x86_64` com o executável nativo `CostaLivre2-Launcher-Linux-x64` (não o TAR).
3. Assine os bytes **exatos** do manifesto com Ed25519 usando a chave privada fora do build; escreva os 64 bytes da assinatura como 128 caracteres hex no arquivo `<nome do pacote>.manifest.sig`. Publique pacote, manifesto e assinatura juntos na release estável com a tag exata. Nenhuma release é criada pelos workflows de build.

```json
{
  "schema": "costalivre2-launcher-update-v1",
  "release": "v0.3.6",
  "filename": "CostaLivre2-Launcher-Linux-x64",
  "target": "linux-x86_64",
  "bytes": 0,
  "sha256": "PREENCHA_COM_O_SHA256_REAL_DE_64_CARACTERES"
}
```

O exemplo acima é apenas o formato: substitua o tamanho e o hash pelos valores reais antes de assinar. Confira a instalação a partir de uma versão anterior já compilada com a mesma chave pública. O GitHub também precisa fornecer o digest SHA-256 do pacote; o launcher rejeita qualquer divergência ou assinatura ausente.

## Ferramentas do launcher

- **Aparência:** em **Opções → Visual**, escolha a capa independentemente da cidade, a cor de destaque, o contraste e a opacidade. Em **Opções → Abas**, fixe até três abas e ordene-as por prioridade. A vinheta opcional fica em **Opções → Som**. No Linux, a vinheta usa o player de áudio que estiver disponível (`pw-play`, `paplay`, `aplay` ou `ffplay`); se não houver nenhum, o launcher continua sem som. Na aba **Jogo**, **Miniplayer** abre uma janela compacta; **Modo sofá** usa tela cheia e controles maiores. As duas têm um botão para voltar à interface completa.
- **Prontidão e modo offline:** Ferramentas verifica os arquivos do jogador Unity e a disponibilidade do runtime sem executar o jogo. Em modo offline, o launcher para de iniciar consultas ao GitHub e sincronização de amigos, mas mantém a opção de abrir a instalação existente. Esse modo não impede o jogo de acessar a rede por conta própria. O diagnóstico depois de uma falha usa o código de saída e, quando disponível, apenas o trecho recente do log local.
- **Wine / Proton:** para a edição Windows no Linux, escolha o runtime em Ferramentas. A escolha usa um prefixo separado por runtime. Mudar o runtime não migra saves; selecione o runtime anterior para voltar ao perfil existente. Builds Linux nativas não usam esses runtimes.
- **Pacote de transferência:** em um PC online, consulte a release e informe um caminho absoluto para um novo arquivo, por exemplo `/home/usuario/CostaLivre2.cl2bundle`. **Exportar pacote** baixa e verifica o arquivo oficial e não inclui configurações, saves ou mods locais. Para importar sem internet, anote o código SHA-256 mostrado pelo launcher de origem e informe-o no PC de destino. Obtenha esse código diretamente do remetente confiável, por um canal separado do arquivo; um código que veio junto do pacote não é prova da origem. Sem código, a importação exige prova de assinatura válida da release ou consulta online aos metadados do GitHub. Ela não baixa o jogo de novo.
- **Mudar de disco:** informe um caminho absoluto para uma pasta que ainda não existe, com o diretório pai já criado. O launcher copia, verifica a instalação e só então troca o local ativo. Preserva a pasta antiga, não segue links de drive do Wine e mantém saves/prefixos no perfil escolhido. Se o disco sumir, não cria um novo perfil sem aviso.
- **Backups de saves:** com o jogo fechado, copie os saves locais conhecidos em Ferramentas. Nuvem, senhas, tokens e preferências genéricas ficam de fora. Quando há evidência de um save gravado por uma build mais nova, o launcher avisa antes de abrir a build antiga. Ausência de aviso não garante compatibilidade de um save sem proveniência.
- **Histórico e recuperação:** Ferramentas registra resultados locais de instalação, verificação, reparo, importação, atualização, backup e restauração. Se a última transferência não tiver terminado, o launcher verifica a instalação ativa antes de recomendar reparo. Uma release republicada com outro arquivo é destacada e exige atualização manual. Erros de transferência distinguem entre conexão, limite do GitHub e conteúdo que não bate com o arquivo esperado.

### Retomar uma mudança de pasta
Se a cópia terminou mas a preferência não pôde ser gravada, corrija a permissão e
informe o mesmo destino em **Ferramentas**. O launcher só reutiliza a cópia depois
de comparar os arquivos novamente, inclusive o progresso. Se a origem mudou,
escolha um novo destino vazio. É possível cancelar até a etapa de consolidação.
Nenhuma pasta existente é sobrescrita ou removida nessa operação.

### Modo sofá e gerenciamento

- Modo sofá: use o direcional ou analógico esquerdo para navegar, A para confirmar e B para voltar. Os botões na tela fazem as mesmas ações pelo mouse.
- **Gerenciar instalação** abre um painel sem sair da janela. Dá para abrir a pasta, verificar ou reparar a instalação e confirmar a remoção das versões gerenciadas. O launcher e seus saves, backups, perfis Proton/Wine e preferências são preservados. Se encontrar arquivos extras na pasta do pacote, o launcher interrompe a remoção em vez de apagá-los.

- A interface indica controles Xbox ou PlayStation quando reconhecidos, ou usa símbolos neutros. A preferência é pelo controle que enviou a última ação.
- Instalações manuais confirmam destino, versão e tamanho do download antes de começar. Durante a transferência, a barra separa download, verificação e instalação. Avisos curtos não bloqueiam a janela.
- O atalho opcional abre o launcher com o ícone oficial. Ele só é criado depois da instalação ser concluída. Em modo offline o launcher não consulta releases; no Linux, sair da etapa de inicialização não comprova que a janela do jogo abriu.

### Convites de sala no launcher
Em uma build do jogo com suporte a links, aberta pelo launcher, use **Multiplayer → Copiar link** dentro de uma sala Unity Relay. O código simples continua disponível. O destino pode abrir o link no Windows instalado pelo Setup, em um Linux cujo ambiente reconheça o manipulador instalado pelo launcher, ou colar o link em **Amigos**. O launcher mantém um convite local por vez e exige confirmação em **Entrar**; não abre jogos sozinho ao seguir um link. Se a tag instalada não for a do anfitrião, instale a tag exibida e volte a Amigos. O convite continua até ser limpo, substituído ou expirar e não inicia atualizações por conta própria. Nome, sala, capacidade, autenticação e senha continuam tratados pelo jogo. Se o jogo já estiver aberto, use seu menu Online ou feche o jogo antes de abrir pelo convite. A lista Amigos não mostra quem aceita entradas e não oferece ingresso automático a partir da presença; Unity Friends não fornece essa permissão na consulta de presença usada aqui.

### Perfis gráficos e capturas reais

Em **Opções → Jogo → Perfil gráfico do jogo**, escolha **Do jogo**, **Leve**, **Equilibrado** ou **Qualidade**. A sugestão usa RAM e núcleos lógicos detectados, não mede GPU, latência ou FPS. Os perfis não mudam os saves nem sobrescrevem as configurações gráficas existentes; exigem a build do jogo que reconhece `--cl2-quality`. O modo 960 × 540 antigo continua disponível separadamente.

Para comparar a mesma cena, use uma build compatível, em sessão solo e resolução de até 1280 × 720. Enquadre no Modo Foto (F6) e pressione F8. O jogo exporta três PNGs do enquadramento congelado em `Fotos/Comparacao-…`; o launcher mostra o conjunto da captura mais recente do perfil ativo ao clicar **Comparar perfis**. As capturas ficam no computador. Para incluir um conjunto como padrão de uma build, copie os três PNGs gerados para `Assets/StreamingAssets/LauncherPreviews/` antes de compilar. Sem um conjunto completo, a interface compara os ajustes escritos e não simula capturas.

### Instalar e reparar

O botão de instalação mantém o lugar enquanto baixa, verifica e instala. A confirmação mostra o download anunciado, a estimativa de espaço expandido quando disponível e a folga no disco; nunca trata uma estimativa como prova de espaço suficiente. Se os arquivos já conferem, o reparo evita o download; se algum precisa ser reposto, autentica o ZIP oficial e substitui só o que está danificado. Os releases atuais não oferecem hashes assinados de arquivos avulsos; quando há dano o ZIP ainda precisa ser baixado.

### Falhas durante atualização e abertura

- Se o disco estiver quase cheio, libere espaço no volume da biblioteca e tente de novo. A pré-verificação reserva espaço para a parte ainda não baixada **e** para a cópia integral usada na verificação. A extração tem orçamento separado. Desconexões podem ser retomadas; falta de espaço, permissão, pacote inválido e cancelamento não entram no ciclo automático de tentativas.
- Depois que o jogo fecha, o launcher reconfere o inventário e o SHA-256 dos arquivos preparados antes de trocar de versão. É possível cancelar até o início da aplicação. Se a troca já ocorreu mas a conferência final falhou, o launcher informa que a versão está aplicada com verificação pendente. Use **Verificar prontidão** ou volte à versão anterior.
- A limpeza automática evita remover arquivos não cadastrados e não descarta versões mais antigas sem conferir a cópia de retorno. Quando a versão mais recente de retorno está comprovadamente danificada, a seleção pode voltar uma geração a mais. Por segurança, uma pasta desconhecida pode continuar ocupando espaço.
- Se o jogo encerrar imediatamente, mesmo com código zero, o diagnóstico distingue uma saída sem erro de uma falha registrada pela Unity. Só há atalho para o log do processo encerrado quando existe um arquivo local novo e não vazio. O texto do log não é copiado para a mensagem.

### Retomada segura do pacote

- `downloads/package.partial` e `downloads/package.json`, dentro da biblioteca, são staging separado das versões instaladas. O cache é limitado a **um pacote**, de até 2 GiB, vinculado à tag, asset, origem exata, formato, tamanho, publicação e SHA-256 esperados. Trocar de pacote invalida somente esse staging, nunca a instalação ou os saves.
- Cancelar, fechar, perder a conexão ou falhar na extração/ativação preserva os bytes já escritos. Para continuar, inicie novamente a mesma instalação/atualização/reparação após consultar o catálogo. Um pacote completo também pode ser reutilizado; permanece no cache até selecionar outro pacote. Exportações avulsas de `.cl2bundle` usam staging temporário e não conservam parciais após encerrar a operação.
- A retomada usa `Range` e `If-Range` com ETag forte ou Last-Modified quando disponíveis. Só aceita `206` com offset e tamanho total corretos. Um `200` reinicia o arquivo, sem concatenar; um `416` coerente reinicia de forma limitada. Respostas incompatíveis e SHA-256 incorreto invalidam os bytes do cache. Erros de rede têm no máximo três tentativas; rate limit não é contornado.
- Antes de extrair, o launcher verifica o **SHA-256 de todos os bytes**, inclusive os recuperados do disco, em uma cópia publicada sem sobrescrever arquivos. Assinatura configurada e restrições de origem/redirecionamento continuam obrigatórias. Metadados locais não substituem a autenticação da release.
- Velocidade e ETA contam apenas os bytes transferidos nesta tentativa; o progresso inclui o prefixo retomado. O orçamento considera os bytes ainda ausentes, uma cópia verificada do pacote, expansão e reserva de disco. Falta de espaço ou permissão mantém a versão ativa e o parcial recuperável.
- Windows x64 e Linux x64 continuam usando o ZIP Windows, com Proton/umu ou Wine no Linux; reparo/rollback de TAR.GZ Linux legado continuam disponíveis.

## Estúdio do launcher

Na aba **Início**, abra **Estúdio** na fileira de atalhos abaixo das informações de instalação. Clique em
**Salvar ajustes** antes de fechar. As opções ficam em `studio.json` na biblioteca.
O overlay, a coleta de métricas, o fundo animado, a atualização diferencial e a
deduplicação começam desativados. Tudo roda no PC, sem modificar o projeto Unity.

### Overlay e sessões

- **Linux x64** usa uma instalação recente de [MangoHud](https://github.com/flightlessmango/MangoHud)
  com a camada Vulkan disponível no ambiente do jogo, inclusive Wine/DXVK ou
  Proton/VKD3D. O launcher configura apenas o processo iniciado. Não cobre OpenGL
  nativo sem a camada apropriada. A API exibida é a do runtime de renderização.
- **Windows x64** usa Windows PowerShell 5.1, WPF e os contadores CIM. Jogue em
  janela ou janela sem borda. Para FPS, tempos de quadro e runtime de apresentação
  (como DXGI), instale o [PresentMon de console](https://github.com/GameTechDev/PresentMon)
  com suporte a `--v1_metrics`, nome `PresentMon.exe` no PATH e permissão para
  captura ETW. O painel procura a versão da API no início do Player.log da sessão.
  DXGI sozinho não distingue D3D11 de D3D12. A janela acompanha o
  jogo em primeiro plano. CPU é global, GPU 3D, RAM e VRAM são do processo quando
  disponíveis. O 1% low do painel usa até os 600 quadros mais recentes.
- Selecione métricas, canto e tamanho da fonte. Para registrar sessões, marque
  a opção de estatísticas, dê um nome ao percurso e abra o jogo pelo launcher.
  Mantenha o launcher aberto até o encerramento. O nome identifica a sessão
  inteira. Ao registrar estatísticas, o launcher acompanha as mudanças nos
  pontos salvos do slot solo e agrupa os quadros até três segundos antes ou
  depois de cada nova posição. O alinhamento é estimado pelo fim do registro
  e requer CSV com elapsed do MangoHud ou TimeInSeconds do PresentMon. Menus,
  gravações atrasadas e encerramento do runtime podem deslocar a estimativa.
  Sem novos pontos válidos, só aparece a medição geral. Use **Sessões** para
  conferir os recortes por região. Para comparar Wine e Proton, repita o
  mesmo percurso em cada runtime, lembrando que os perfis de saves são separados.
- **Sessões** agrupa por região, versão e runtime. O resumo usa até 3 milhões
  de quadros por sessão, FPS calculado pela duração média e 1% low calculado
  pela duração média do 1% mais lento. A análise de carga por região depende
  das colunas de uso do MangoHud. Contadores ausentes não provam um gargalo.
  Sem captura, apenas duração e resultado ficam disponíveis. O histórico local
  guarda até mil sessões em `studio-runs.json`. O botão de exportação grava
  `retrospectiva.txt` na biblioteca. Logs brutos temporários podem ocupar espaço
  durante sessões longas. O histórico grava regiões e estatísticas, sem armazenar coordenadas ou credenciais.

### Mapa, garagem e personalização

O mapa esquemático usa os limites, vias e pontos de interesse do jogo.
Escolha uma região e um destino. Laranja marca o destino e verde marca
a última posição solo quando estiver na região visível. A distância é em
linha reta. A capa animada continua ilustrativa.

A garagem mostra os veículos próprios e indica o ativo no slot solo selecionado.
Sem veículos ou sem um save válido, exibe o catálogo identificado como prévia.
O Estúdio lê as cópias transacionais locais .0/.1 e confere revisão e SHA-256
sem escrever no perfil. **Reler save** atualiza as duas telas. A integração
usa o formato de CostaSlots e CostaLedger e os dados de CostaCity e CostaDealership
da revisão 4305e91 de CostaLivre2. **Do save** aplica a pintura RGB salva
ao modelo e mostra acessórios registrados. A prévia simplificada representa
o aerofólio e o neon. A troca de cor no Estúdio só afeta a visualização.

Para carregar geometria exportada, coloque os arquivos ao lado do executável
do jogo, na pasta `Estudio3D`. Sem jogo instalado, use `Estudio3D` dentro da
biblioteca do launcher. **Reler save** também recarrega os modelos.

- Mapa em `map/santa-luz.obj`, `calado.obj`, `antutu.obj`, `vice-city.obj`,
  `ilha-das-garcas.obj` ou `rodovia.obj`. Exporte em metros, com X, Y e Z
  nas coordenadas do Unity e Y para cima. O launcher mantém os marcadores
  alinhados e a distância usa as coordenadas originais.
- Garagem em `garage/<ID>.obj`, com os IDs de 0 a 19 do catálogo do jogo.
  Para incluir os acessórios de uma configuração específica, exporte a
  variante completa em `garage/<ID>-<build em 16 dígitos hexadecimais>.obj`.
  O Estúdio escolhe a variante com base nos 64 bits de personalização do save.
  Use `usemtl body` nas faces pintáveis. O MTL com o mesmo nome fornece
  cores difusas `Kd`. Texturas e materiais do Unity não são carregados.
- Cada OBJ aceita até 60 mil triângulos e 8 MB. Modelos ausentes ou inválidos
  deixam a visualização esquemática disponível. Para examinar um modelo avulso,
  use **Importar OBJ**. Gire com o mouse e ajuste a câmera pelos controles.

O simulador usa potência constante, eficiência
de 85%, resistência ao rolamento de 0,013 e arrasto aerodinâmico em pista plana.
Não lê a garagem ou a física do jogo.

No painel, arraste cartões para mover e use o triângulo para redimensionar.
Em **Visual**, use cores #RRGGBB e um caminho absoluto para exportar ou importar
o tema JSON com as posições dos cartões. A capa 3D respeita as opções de redução
de movimento e modo leve. Em **Sistema**, ative a captura Vulkan e salve antes de jogar. Um loader
compatível com VK_LOADER_LAYERS_ENABLE e a camada VK_LAYER_fossilize geram
capturas temporárias da sessão. Após sair normalmente, mantenha o launcher
aberto para executar fossilize-replay do PATH. Reabra o Estúdio para ver o
resultado. Também é possível processar um .foz local manualmente. O cache
depende da GPU e do driver. A primeira partida ainda precisa gerar pipelines,
e DirectX nativo não é coberto. O aquecimento interno do Unity é independente.

### Distribuição por blocos

Para uma release, execute `costa-livre-launcher --block-index jogo.zip` e
publique o arquivo gerado `jogo.zip.blocks` ao lado do ZIP, com o mesmo nome
base. O índice contém os SHA-256 binários concatenados de blocos alinhados de
1 MiB, inclusive o bloco final menor. O launcher compara com o pacote anterior
em cache e solicita os intervalos restantes por HTTP Range. Sem índice, espaço
suficiente, suporte a intervalos ou com hash divergente, usa a transferência
normal. O índice não substitui o SHA-256 autenticado do pacote. Mudanças no
alinhamento ou na compressão podem reduzir a economia.

A deduplicação usa reflink entre a versão ativa e a nova instalação, para arquivos
idênticos de pelo menos 64 KiB. Exige suporte do volume, por exemplo Btrfs,
XFS com reflinks ou ReFS compatível. Em NTFS comum, mantém as cópias separadas.
O instalador ainda precisa de espaço para extrair e conferir o pacote inteiro.
